//! Reading the settings again while the server runs (SIGHUP, like
//! PostgreSQL's).
//!
//! The settings file and the `-c` options are read as at the start. If
//! anything in them is wrong, nothing changes. Otherwise the settings that
//! can change take effect ([`Config::reload_from`]); a change to one that
//! needs a restart is logged and stays pending. What "take effect" means is
//! up to the caller, which hands the new values to the parts of the server
//! that use them.

use std::path::{Path, PathBuf};

use super::config::Config;
use super::log::log;
use crate::sql::settings::ServerSetting;

/// The settings of `path` (none if it does not exist) and then `opts`.
pub fn read_config(path: &Path, opts: &[String]) -> Result<Config, String> {
    let mut cfg = Config::default();
    if path.exists() {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display()))?;
        cfg.apply_file(&text)
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    for o in opts {
        cfg.apply_option(o).map_err(|e| e.to_string())?;
    }
    cfg.validate().map_err(|e| e.to_string())?;
    Ok(cfg)
}

/// The running server's settings and where they came from.
#[derive(Debug)]
pub struct Reloader {
    path: PathBuf,
    opts: Vec<String>,
    running: Config,
    /// Settings changed in the file that wait for a restart.
    pending: Vec<&'static str>,
}

impl Reloader {
    pub fn new(path: &Path, opts: &[String], running: Config) -> Self {
        Self {
            path: path.to_owned(),
            opts: opts.to_vec(),
            running,
            pending: Vec::new(),
        }
    }

    /// The settings in effect.
    pub fn running(&self) -> &Config {
        &self.running
    }

    /// The settings that wait for a restart.
    pub fn pending(&self) -> &[&'static str] {
        &self.pending
    }

    /// Every setting, for tm_settings.
    pub fn rows(&self) -> Vec<ServerSetting> {
        self.running
            .settings()
            .into_iter()
            .zip(Config::default().settings())
            .map(|(s, default)| ServerSetting {
                pending_restart: self.pending.contains(&s.name),
                name: s.name,
                value: s.value,
                default: default.value,
                reload: s.reload,
            })
            .collect()
    }

    /// Reads the settings again and logs what changed. False, with
    /// nothing changed, if they have errors.
    pub fn reload(&mut self) -> bool {
        log("LOG", None, "reloading configuration files");
        let new = match read_config(&self.path, &self.opts) {
            Ok(c) => c,
            Err(e) => {
                log(
                    "ERROR",
                    None,
                    &format!("configuration contains errors, no changes were applied: {e}"),
                );
                return false;
            }
        };
        self.pending.clear();
        for (old, new) in self.running.settings().iter().zip(new.settings()) {
            if old.value == new.value {
                continue;
            }
            let name = new.name;
            if new.reload {
                log(
                    "LOG",
                    None,
                    &format!("parameter \"{name}\" changed to \"{}\"", new.value),
                );
            } else {
                self.pending.push(name);
                log(
                    "LOG",
                    None,
                    &format!(
                        "parameter \"{name}\" cannot be changed without restarting the server"
                    ),
                );
            }
        }
        self.running.reload_from(&new);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn reload_applies_what_it_can_and_nothing_on_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tidemark.conf");
        let opts = ["sync_timeout=3s".to_owned()];
        std::fs::write(&path, "port = 6000\nlock_timeout = 1s\n").unwrap();
        let mut r = Reloader::new(&path, &opts, read_config(&path, &opts).unwrap());

        // A -c option stays in force over the file; a removed setting
        // goes back to its default.
        std::fs::write(
            &path,
            "port = 6001\nstatement_timeout = 5s\nsync_timeout = 9s\n",
        )
        .unwrap();
        assert!(r.reload());
        assert_eq!(r.running().port, 6000);
        assert_eq!(r.pending(), ["port"]);
        let rows = r.rows();
        let row = |n: &str| rows.iter().find(|s| s.name == n).unwrap().clone();
        let port = row("port");
        assert_eq!(
            (port.value.as_str(), port.default.as_str()),
            ("6000", "5432")
        );
        assert!(port.pending_restart && !port.reload);
        let st = row("statement_timeout");
        assert_eq!((st.value.as_str(), st.default.as_str()), ("5s", "0"));
        assert!(!st.pending_restart && st.reload);
        assert_eq!(r.running().statement_timeout, Some(Duration::from_secs(5)));
        assert_eq!(r.running().lock_timeout, None);
        assert_eq!(r.running().sync_timeout, Duration::from_secs(3));

        std::fs::write(&path, "statement_timeout = 6s\nnonsense = 1\n").unwrap();
        assert!(!r.reload());
        assert_eq!(r.running().statement_timeout, Some(Duration::from_secs(5)));
        assert_eq!(r.pending(), ["port"], "as after the last good reload");

        std::fs::write(&path, "port = 6000\n").unwrap();
        assert!(r.reload());
        assert!(r.pending().is_empty());
        assert_eq!(r.running().statement_timeout, None);
    }
}
