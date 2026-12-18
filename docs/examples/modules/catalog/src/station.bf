//! Public operations on weather stations.

/// A weather station with a private display name.
pub opaque type Station = { name: Str }

/// Construct a station. Supply a human-readable name.
pub fn station(name: Str) -> Station {
    Station { name: name }
}

fn prefix() -> Str { "Station " }

/// Format a station label.
pub fn label(s: Station) -> Str {
    prefix() + s.name
}
