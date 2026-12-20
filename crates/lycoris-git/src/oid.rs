//! `Oid`: a git object id, independent of gix in the public API.

use std::fmt;
use std::str::FromStr;

/// A SHA-1 git object id.
///
/// Displays as 40 lowercase hex digits; [`short`](Oid::short) gives the abbreviated form the
/// UI shows. Wraps the gix type so callers never depend on gix.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Oid(gix::ObjectId);

impl Oid {
    /// The first `len` hex digits (at most 40), for display.
    pub fn short(&self, len: usize) -> String {
        let mut hex = self.0.to_hex().to_string();
        hex.truncate(len);
        hex
    }

    /// The raw 20 bytes.
    pub fn as_bytes(&self) -> &[u8] {
        self.0.as_bytes()
    }
}

impl From<gix::ObjectId> for Oid {
    fn from(id: gix::ObjectId) -> Oid {
        Oid(id)
    }
}

impl From<gix::Id<'_>> for Oid {
    fn from(id: gix::Id<'_>) -> Oid {
        Oid(id.detach())
    }
}

impl From<Oid> for gix::ObjectId {
    fn from(oid: Oid) -> gix::ObjectId {
        oid.0
    }
}

impl FromStr for Oid {
    type Err = InvalidOid;

    /// Parses 40 hex digits (either case).
    fn from_str(hex: &str) -> Result<Oid, InvalidOid> {
        if hex.len() != 40 {
            return Err(InvalidOid(hex.to_owned()));
        }
        gix::ObjectId::from_hex(hex.as_bytes())
            .map(Oid)
            .map_err(|_| InvalidOid(hex.to_owned()))
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.to_hex(), f)
    }
}

impl fmt::Debug for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Oid({})", self.0.to_hex())
    }
}

/// A string that is not a full hex object id.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a 40-digit hex object id")]
pub struct InvalidOid(String);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_hex() {
        let hex = "0123456789abcdef0123456789abcdef01234567";
        let oid: Oid = hex.parse().unwrap();
        assert_eq!(oid.to_string(), hex);
        assert_eq!(oid.short(7), "0123456");
        assert_eq!(
            "0123456789ABCDEF0123456789ABCDEF01234567".parse::<Oid>(),
            Ok(oid)
        );
        assert!("0123".parse::<Oid>().is_err());
        assert!(
            "z123456789abcdef0123456789abcdef01234567"
                .parse::<Oid>()
                .is_err()
        );
    }
}
