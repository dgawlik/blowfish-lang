use super::*;

fn output(input: &str, size: usize, threads: usize) -> String {
    aggregate(input.as_bytes(), size, threads)
        .unwrap()
        .render()
        .unwrap()
}

#[test]
fn integer_rounding() {
    for (total, count, expected) in [
        (23, 2, 12),
        (-23, 2, -11),
        (-5, 3, -2),
        (-1, 3, 0),
        (999_000_000_000, 1_000_000_000, 999),
        (-999_000_000_000, 1_000_000_000, -999),
    ] {
        assert_eq!(
            Stats {
                low: -999,
                high: 999,
                total,
                count
            }
            .mean(),
            expected
        );
    }
}

#[test]
fn every_split_and_java_order() {
    let input =
        "Z;-0.0\r\n\u{e000};9.9\nA;-99.9\nAA;0.1\nA;99.9\n\u{e000};10.0\n\u{1f642};1.2\nZ;-0.1";
    let expected = "{A=-99.9/0.0/99.9, AA=0.1/0.1/0.1, Z=-0.1/0.0/0.0, \u{1f642}=1.2/1.2/1.2, \u{e000}=9.9/10.0/10.0}";
    for threads in [0, 3] {
        assert_eq!(output("", 8, threads), "{}");
        for size in 1..=input.len() {
            assert_eq!(output(input, size, threads), expected);
        }
        let name = "x".repeat(100);
        assert_eq!(
            output(&format!("{name};-99.9\r\n"), 1, threads),
            format!("{{{name}=-99.9/-99.9/-99.9}}")
        );
    }
}

#[test]
fn first_bad_row_survives_worker_reuse() {
    let long = format!("{};1.0", "x".repeat(101));
    let tail = "x".repeat(108);
    for row in [
        "", ";1.0", "X;", "X;1", "X;-", "X;1.00", "X;+1.0", "X;100.0", "X;1.a", "missing", &long,
        &tail,
    ] {
        let input = format!("{}{row}\nbroken\n{tail}", "A;0.0\n".repeat(9));
        for threads in [0, 3] {
            for size in [1, 6, 17, 256] {
                assert!(matches!(
                    aggregate(input.as_bytes(), size, threads),
                    Err(Error::InvalidRow(10))
                ));
            }
        }
    }
}

#[test]
fn merge_unequal_counts_before_rounding() {
    let input = "A;0.0\nA;0.1\nA;0.0\nB;-9.9\nB;-9.8\n".repeat(127);
    for threads in [0, 1, 2, 3, 8, 12] {
        for size in [11, 64, 257, 8192] {
            assert_eq!(
                output(&input, size, threads),
                "{A=0.0/0.0/0.1, B=-9.9/-9.8/-9.8}"
            );
        }
    }
}

#[test]
fn read_failure_with_workers_in_flight() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("simulated failure"))
        }
    }
    let input = b"A;1.0\nB;2.0\n".as_slice().chain(Broken);
    assert!(matches!(aggregate(input, 6, 4), Err(Error::Read(_))));
}
