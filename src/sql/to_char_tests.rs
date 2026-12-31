//! to_char(): the answers are PostgreSQL 18.3's, in the C locale.

use super::func_tests::check;

#[test]
fn to_char_answers_as_postgres() {
    check(
        "",
        &[
            (
                "select to_char(v, '9,999.99') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "      .00\n    -1.00\n    12.45\n  -123.00\n 1,234.57\n      .05",
            ),
            (
                "select to_char(v::float8, '9,999.99'), to_char(v::int, '9,999.99') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "    -7.00|    -7.00\n   111.00|   111.00\n 3,999.00| 3,999.00",
            ),
            (
                "select to_char(v, 'FM9,999.99') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "0.\n-1.\n12.45\n-123.\n1,234.57\n.05",
            ),
            (
                "select to_char(v::float8, 'FM9,999.99'), to_char(v::int, 'FM9,999.99') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "-7.|-7.\n111.|111.\n3,999.|3,999.",
            ),
            (
                "select to_char(v, '0999.9') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                " 0000.0\n-0001.0\n 0012.5\n-0123.0\n 1234.6\n 0000.1",
            ),
            (
                "select to_char(v::float8, '0999.9'), to_char(v::int, '0999.9') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "-0007.0|-0007.0\n 0111.0| 0111.0\n 3999.0| 3999.0",
            ),
            (
                "select to_char(v, 'FM990.00') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "0.00\n-1.00\n12.45\n-123.00\n###.##\n0.05",
            ),
            (
                "select to_char(v::float8, 'FM990.00'), to_char(v::int, 'FM990.00') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "-7.00|-7.00\n111.00|111.00\n###.##|###.##",
            ),
            (
                "select to_char(v, 'S999') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "  +0\n  -1\n +12\n-123\n+###\n  +0",
            ),
            (
                "select to_char(v::float8, 'S999'), to_char(v::int, 'S999') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "  -7|  -7\n+111|+111\n+###|+###",
            ),
            (
                "select to_char(v, '999S') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "  0+\n  1-\n 12+\n123-\n###+\n  0+",
            ),
            (
                "select to_char(v::float8, '999S'), to_char(v::int, '999S') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "  7-|  7-\n111+|111+\n###+|###+",
            ),
            (
                "select to_char(v, '999MI') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "  0 \n  1-\n 12 \n123-\n### \n  0 ",
            ),
            (
                "select to_char(v::float8, '999MI'), to_char(v::int, '999MI') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "  7-|  7-\n111 |111 \n### |### ",
            ),
            (
                "select to_char(v, 'PL999') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "+   0\n   -1\n+  12\n -123\n+ ###\n+   0",
            ),
            (
                "select to_char(v::float8, 'PL999'), to_char(v::int, 'PL999') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "   -7|   -7\n+ 111|+ 111\n+ ###|+ ###",
            ),
            (
                "select to_char(v, 'SG999') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "+  0\n-  1\n+ 12\n-123\n+###\n+  0",
            ),
            (
                "select to_char(v::float8, 'SG999'), to_char(v::int, 'SG999') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "-  7|-  7\n+111|+111\n+###|+###",
            ),
            (
                "select to_char(v, '999PR') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "   0 \n  <1>\n  12 \n<123>\n ### \n   0 ",
            ),
            (
                "select to_char(v::float8, '999PR'), to_char(v::int, '999PR') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "  <7>|  <7>\n 111 | 111 \n ### | ### ",
            ),
            (
                "select to_char(v, 'FM999PR') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "0\n<1>\n12\n<123>\n###\n0",
            ),
            (
                "select to_char(v::float8, 'FM999PR'), to_char(v::int, 'FM999PR') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "<7>|<7>\n111|111\n###|###",
            ),
            (
                "select to_char(v, '999th') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "   0th\n  -1\n  12th\n-123\n ###\n   0th",
            ),
            (
                "select to_char(v::float8, '999th'), to_char(v::int, '999th') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "  -7|  -7\n 111th| 111th\n ###| ###",
            ),
            (
                "select to_char(v, '99V99') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "    0\n -100\n 1245\n-####\n ####\n    5",
            ),
            (
                "select to_char(v::float8, '99V99'), to_char(v::int, '99V99') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                " -700| -700\n ####| ####\n ####| ####",
            ),
            (
                "select to_char(v, 'RN') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "###############\n###############\n            XII\n###############\n        MCCXXXV\n###############",
            ),
            (
                "select to_char(v::float8, 'RN'), to_char(v::int, 'RN') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "###############|###############\n            CXI|            CXI\n      MMMCMXCIX|      MMMCMXCIX",
            ),
            (
                "select to_char(v, 'FMrn') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "###############\n###############\nxii\n###############\nmccxxxv\n###############",
            ),
            (
                "select to_char(v::float8, 'FMrn'), to_char(v::int, 'FMrn') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "###############|###############\ncxi|cxi\nmmmcmxcix|mmmcmxcix",
            ),
            (
                "select to_char(v, '9.99EEEE') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                " 0.00e+00\n-1.00e+00\n 1.25e+01\n-1.23e+02\n 1.23e+03\n 5.00e-02",
            ),
            (
                "select to_char(v::float8, '9.99EEEE'), to_char(v::int, '9.99EEEE') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "-7.00e+00|-7.00e+00\n 1.11e+02| 1.11e+02\n 4.00e+03| 4.00e+03",
            ),
            (
                "select to_char(v, '9,999,999.99') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "          .00\n        -1.00\n        12.45\n      -123.00\n     1,234.57\n          .05",
            ),
            (
                "select to_char(v::float8, '9,999,999.99'), to_char(v::int, '9,999,999.99') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "        -7.00|        -7.00\n       111.00|       111.00\n     3,999.00|     3,999.00",
            ),
            (
                "select to_char(v, 'B999') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "   0\n  -1\n  12\n-123\n ###\n   0",
            ),
            (
                "select to_char(v::float8, 'B999'), to_char(v::int, 'B999') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "  -7|  -7\n 111| 111\n ###| ###",
            ),
            (
                "select to_char(v, 'FM0.99') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "0.\n-1.\n#.##\n-#.##\n#.##\n0.05",
            ),
            (
                "select to_char(v::float8, 'FM0.99'), to_char(v::int, 'FM0.99') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "-7.|-7.\n#.##|#.##\n#.##|#.##",
            ),
            (
                "select to_char(v, '9.9') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "  .0\n-1.0\n #.#\n-#.#\n #.#\n  .1",
            ),
            (
                "select to_char(v::float8, '9.9'), to_char(v::int, '9.9') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "-7.0|-7.0\n #.#| #.#\n #.#| #.#",
            ),
            (
                "select to_char(v, 'L999') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "    0\n   -1\n   12\n -123\n  ###\n    0",
            ),
            (
                "select to_char(v::float8, 'L999'), to_char(v::int, 'L999') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "   -7|   -7\n  111|  111\n  ###|  ###",
            ),
            (
                "select to_char(v, 'FM\"n=\"999') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "n=0\nn=-1\nn=12\nn=-123\nn=###\nn=0",
            ),
            (
                "select to_char(v::float8, 'FM\"n=\"999'), to_char(v::int, 'FM\"n=\"999') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "n=-7|n=-7\nn=111|n=111\nn=###|n=###",
            ),
            (
                "select to_char(v, '000-00-0000') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                " 000-00-0000\n-000-00-0001\n 000-00-0012\n-000-00-0123\n 000-00-1235\n 000-00-0000",
            ),
            (
                "select to_char(v::float8, '000-00-0000'), to_char(v::int, '000-00-0000') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "-000-00-0007|-000-00-0007\n 000-00-0111| 000-00-0111\n 000-00-3999| 000-00-3999",
            ),
            (
                "select to_char(v, 'FM09.90') from (values (1,0),(2,-1),(3,12.45),(4,-123),(5,1234.567),(6,0.05)) a(i,v) order by i",
                "00.00\n-01.00\n12.45\n-##.##\n##.##\n00.05",
            ),
            (
                "select to_char(v::float8, 'FM09.90'), to_char(v::int, 'FM09.90') from (values (1,-7),(2,111),(3,3999)) a(i,v) order by i",
                "-07.00|-07.00\n##.##|##.##\n##.##|##.##",
            ),
            (
                "select to_char(v, 'YYYY-MM-DD\"T\"HH24:MI:SS.MS US') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "2024-02-29T00:00:00.000 000000\n2021-01-03T23:59:59.987 987654\n1999-11-22T12:05:09.500 500000\n0044-03-15T00:00:00.000 000000",
            ),
            (
                "select to_char(v, 'Day, DD Month YYYY|FMDay, FMDD FMMonth|DAY dy Mon') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "Thursday , 29 February  2024|Thursday, 29 February|THURSDAY  thu Feb\nSunday   , 03 January   2021|Sunday, 3 January|SUNDAY    sun Jan\nMonday   , 22 November  1999|Monday, 22 November|MONDAY    mon Nov\nFriday   , 15 March     0044|Friday, 15 March|FRIDAY    fri Mar",
            ),
            (
                "select to_char(v, 'HH12:MI AM hh p.m.') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "12:00 AM 12 a.m.\n11:59 PM 11 p.m.\n12:05 PM 12 p.m.\n12:00 AM 12 a.m.",
            ),
            (
                "select to_char(v, 'Q CC WW IW W D ID DDD IDDD J') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "1 21 09 09 5 5 4 060 060 2460370\n1 21 01 53 1 1 7 003 371 2459218\n4 20 47 47 4 2 1 326 323 2451505\n1 -01 11 11 3 6 5 074 075 1705428",
            ),
            (
                "select to_char(v, 'IYYY IYY IY I YYY YY Y Y,YYY') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "2024 024 24 4 024 24 4 2,024\n2020 020 20 0 021 21 1 2,021\n1999 999 99 9 999 99 9 1,999\n0044 044 44 4 044 44 4 0,044",
            ),
            (
                "select to_char(v, 'RM rm FMRM BC a.d.') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "II   ii   II AD a.d.\nI    i    I AD a.d.\nXI   xi   XI AD a.d.\nIII  iii  III BC b.c.",
            ),
            (
                "select to_char(v, 'TZ tz OF TZH:TZM') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "  +00 +00:00\n  +00 +00:00\n  +00 +00:00\n  +00 +00:00",
            ),
            (
                "select to_char(v, 'DDth DDTH FMMMth YYYYth') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "29th 29TH 2nd 2024th\n03rd 03RD 1st 2021st\n22nd 22ND 11th 1999th\n15th 15TH 3rd 0044th",
            ),
            (
                "select to_char(v, 'SSSS FF1 FF2 FF4') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "0 0 00 0000\n86399 9 98 9876\n43509 5 50 5000\n0 0 00 0000",
            ),
            (
                "select to_char(v, '\\\"MM\\\" xyz 한글') from (values (1,'2024-02-29 00:00:00'::timestamp),(2,'2021-01-03 23:59:59.987654'),(3,'1999-11-22 12:05:09.5'),(4,'0044-03-15 BC')) a(i,v) order by i",
                "\"02\" x4z 한글\n\"01\" x1z 한글\n\"11\" x9z 한글\n\"03\" x4z 한글",
            ),
            ("set timezone='America/New_York'", ""),
            (
                "select to_char('2024-07-04 12:00+00'::timestamptz, 'YYYY-MM-DD HH24:MI TZ tz OF TZH:TZM')",
                "2024-07-04 08:00 EDT edt -04 -04:00",
            ),
            (
                "select to_char('2024-01-04 12:00+00'::timestamptz, 'HH24:MI TZ OF')",
                "07:00 EST -05",
            ),
            (
                "select to_char('2024-07-04'::date, 'Dy DD Mon YYYY HH24 TZ')",
                "Thu 04 Jul 2024 00 EDT",
            ),
            ("reset timezone", ""),
            (
                "select to_char(12, '9.9.9')",
                "!42601: multiple decimal points",
            ),
            (
                "select to_char(12, '9V.9')",
                "!42601: cannot use \"V\" and decimal point together",
            ),
            (
                "select to_char(12, 'S9S')",
                "!42601: cannot use \"S\" twice",
            ),
            (
                "select to_char(12, 'S9MI')",
                "!42601: cannot use \"S\" and \"MI\" together",
            ),
            (
                "select to_char(12, 'MI9S')",
                "!42601: cannot use \"S\" and \"PL\"/\"MI\"/\"SG\"/\"PR\" together",
            ),
            (
                "select to_char(12, '9PR9')",
                "!42601: \"9\" must be ahead of \"PR\"",
            ),
            (
                "select to_char(12, 'S9PR')",
                "!42601: cannot use \"PR\" and \"S\"/\"PL\"/\"MI\"/\"SG\" together",
            ),
            (
                "select to_char(12, '9EEEE9')",
                "!42601: \"EEEE\" must be the last pattern used",
            ),
            (
                "select to_char(12, 'FM9EEEE')",
                "!42601: \"EEEE\" is incompatible with other formats",
            ),
            ("select to_char(12, 'RN9')", "            XII"),
            (
                "select to_char(12, '0RN')",
                "!42601: \"RN\" is incompatible with other formats",
            ),
            (
                "select to_char(12, 'RNRN')",
                "!42601: cannot use \"RN\" twice",
            ),
            ("select to_char(12, '')", ""),
            (
                "select to_char(null::int,'9'), to_char(1,null), to_char('2024-01-01'::timestamp,'') is null",
                "NULL|NULL|t",
            ),
            (
                "select to_char('NaN'::numeric,'999'), to_char('NaN'::float8,'99.9'), to_char('Infinity'::float8,'999'), to_char('NaN'::numeric,'9EEEE'), to_char('-Infinity'::float8,'99.9')",
                " NaN| ##.#| ###| #.####|-##.#",
            ),
            (
                "select to_char('abc','9')",
                "!42725: function to_char(unknown, unknown) is not unique",
            ),
            (
                "select to_char(true,'9')",
                "!42883: function to_char(boolean, unknown) does not exist",
            ),
        ],
    );
}
