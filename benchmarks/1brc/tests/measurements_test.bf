use one_brc::{aggregate, mean, parallel}
use std::{fs, rand, testing}

fn test_integer_rounding() {
    testing.assert_eq(mean(23, 2), 12)?
    testing.assert_eq(mean(-23, 2), -11)?
    testing.assert_eq(mean(-5, 3), -2)?
    testing.assert_eq(mean(-1, 3), 0)?
    testing.assert_eq(mean(999000000000, 1000000000), 999)?
    testing.assert_eq(mean(-999000000000, 1000000000), -999)?
    #Ok(())
}

effect fn test_split_records() {
    let path = "one-brc-" + rand.u64().to_str() + ".txt"
    let text = "Z;-0.0\r\nÅ;9.9\nA;-99.9\nAA;0.1\nA;99.9\nÅ;10.0\nZ;-0.1"
    fs.write_text(path, text)?
    let expected = "\{A=-99.9/0.0/99.9, AA=0.1/0.1/0.1, Z=-0.1/0.0/0.0, Å=9.9/10.0/10.0}"
    for size in 1..=text.byte_len() {
        let actual = aggregate(path, size)?
        testing.assert_eq(actual, expected)?
        testing.assert_eq(parallel(path, size, 3)?, expected)?
    }
    fs.delete(path)?
    #Ok(())
}

effect fn test_bad_rows_and_empty_input() {
    let path = "one-brc-" + rand.u64().to_str() + ".txt"
    fs.write_text(path, "")?
    testing.assert_eq(parallel(path, 8, 4)?, "\{}")?
    testing.assert_eq(aggregate(path, 8)?, "\{}")?
    for row in [";1.0", "X;", "X;1", "X;-", "X;1.00", "X;100.0", "X;1.a", "missing"] {
        fs.write_text(path, "Good;0.0\n" + row)?
        let result = aggregate(path, 3)
        testing.assert_eq(result, #InvalidRow(2))?
        testing.assert_eq(parallel(path, 3, 2), #InvalidRow(2))?
    }
    let mut long = "A;1.0\nB;2.0\n"
    for i in 0..108 { long = long + "x" }
    fs.write_text(path, long)?
    testing.assert_eq(aggregate(path, 256), #InvalidRow(3))?
    testing.assert_eq(parallel(path, 256, 4), #InvalidRow(3))?
    fs.delete(path)?
    #Ok(())
}

// Hit the same station on many different workers with unequal block counts.
// Only the global mean should round, including negative ties.
effect fn test_round_robin() {
    let path = "one-brc-" + rand.u64().to_str() + ".txt"
    let mut bytes = Buffer.new()
    for i in 0..127 {
        bytes.extend_from_array(b"A;0.0\nA;0.1\nA;0.0\nB;-9.9\nB;-9.8\n")
    }
    fs.write_bytes(path, bytes.to_array())?
    let expected = "\{A=0.0/0.0/0.1, B=-9.9/-9.8/-9.8}"
    for workers in [1, 2, 3, 8, 12] {
        for size in [11, 64, 257, 8192] {
            testing.assert_eq(parallel(path, size, workers)?, expected)?
        }
    }
    fs.delete(path)?
    #Ok(())
}

effect fn test_worker_shutdown() {
    let path = "one-brc-" + rand.u64().to_str() + ".txt"
    testing.assert_eq(parallel(path, 8, 0), #InvalidWorkerCount)?
    testing.assert_eq(parallel(path, 8, 65), #InvalidWorkerCount)?
    testing.assert_eq(parallel(path, 0, 3), #InvalidBlockSize)?
    testing.assert_eq(parallel(path, 8, 3), #NotFound)?
    // Multiple bad blocks in flight. Report the first, even after wrapping.
    fs.write_text(path, "A;0.0\nA;0.1\nA;0.2\nA;0.3\nA;0.4\nbad\nB;2.0\nbroken\nA;0.5\n")?
    for size in 1..=16 {
        testing.assert_eq(parallel(path, size, 3), #InvalidRow(6))?
    }
    fs.delete(path)?
    #Ok(())
}
