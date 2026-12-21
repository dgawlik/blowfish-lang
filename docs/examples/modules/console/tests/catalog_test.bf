use stations::{station, label}
use std::testing

fn test_label() {
    testing.assert_eq(label(station("Riga")), "Station Riga")?
    #Ok(())
}
