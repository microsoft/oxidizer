// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::{self, Display, Formatter};
use std::time::SystemTime;

use jiff::Timestamp;

/// Fixed-width `SystemTime` formatter using the ECMAScript Date Time String Format.
///
/// For every wall-clock instant the output has the fixed 24-character shape
/// `YYYY-MM-DDTHH:MM:SS.sssZ`: a four-digit year, two-digit calendar and clock
/// fields, exactly three fractional digits (milliseconds, truncated rather than
/// rounded), and the UTC designator `Z`. For example: `2024-08-06T21:30:00.123Z`.
///
/// Unlike the variable-precision output of RFC 3339 / ISO 8601 - which trims
/// trailing fractional zeros and so varies in width - this fixed width keeps
/// tabular columns aligned and guarantees that lexicographic ordering matches
/// chronological ordering.
///
/// The format is defined by the [ECMAScript Date Time String Format](https://tc39.es/ecma262/#sec-date-time-string-format)
/// and is the profile produced by JavaScript's `Date.prototype.toISOString`.
///
/// # Range
///
/// The wrapped instant is a [`jiff::Timestamp`], whose year is in the range
/// `-9999..=9999`. Construct one fallibly with [`TryFrom`], or infallibly (with
/// out-of-range instants saturated to the nearest boundary) via
/// [`SystemTimeExt::display_ecmascript`]. The 24-character width above assumes a
/// non-negative year; years before 1 CE - reachable only by saturating an instant
/// before the minimum - render with a leading `-` and are correspondingly wider.
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EcmaScript(Timestamp);

/// The `strftime` pattern producing the fixed-width ECMAScript representation.
///
/// `%3f` pins the fractional component to exactly three digits and truncates
/// (does not round) any finer precision, matching the .NET `.fff` format.
const FORMAT: &str = "%Y-%m-%dT%H:%M:%S.%3fZ";

impl EcmaScript {
    /// The largest representable instant, `9999-12-30T22:00:00.999Z`.
    pub const MAX: Self = Self(Timestamp::MAX);

    /// The Unix epoch, `1970-01-01T00:00:00.000Z`.
    pub const UNIX_EPOCH: Self = Self(Timestamp::UNIX_EPOCH);
}

impl TryFrom<SystemTime> for EcmaScript {
    type Error = jiff::Error;

    fn try_from(value: SystemTime) -> Result<Self, Self::Error> {
        Ok(Self(Timestamp::try_from(value)?))
    }
}

impl Display for EcmaScript {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        // `FORMAT` is a compile-time constant known to be valid for a timestamp,
        // so the only way jiff's formatter could fail is a programming error in
        // that literal - panicking is the correct response to that.
        Display::fmt(&self.0.strftime(FORMAT), f)
    }
}

/// Extension trait adding ECMAScript-profile formatting to [`SystemTime`].
///
/// This mirrors the shape of `tick::SystemTimeExt` so the capability can be
/// lifted upstream into that trait with minimal changes.
pub trait SystemTimeExt: sealed::Sealed {
    /// Returns a value that formats the time in the ECMAScript Date Time String Format.
    ///
    /// Instants outside the representable range (before year -9999 or after year
    /// 9999) are saturated to the nearest boundary rather than failing.
    fn display_ecmascript(&self) -> impl Display;
}

impl SystemTimeExt for SystemTime {
    fn display_ecmascript(&self) -> impl Display {
        EcmaScript(saturating_timestamp(*self))
    }
}

/// Converts to a [`Timestamp`], saturating out-of-range instants to a boundary.
fn saturating_timestamp(system_time: SystemTime) -> Timestamp {
    match Timestamp::try_from(system_time) {
        Ok(timestamp) => timestamp,
        Err(_) => out_of_range_boundary(system_time < SystemTime::UNIX_EPOCH),
    }
}

/// Selects the saturation boundary for an out-of-range instant: [`Timestamp::MIN`]
/// for instants before the Unix epoch, [`Timestamp::MAX`] for those after it.
fn out_of_range_boundary(before_epoch: bool) -> Timestamp {
    if before_epoch {
        Timestamp::MIN
    } else {
        Timestamp::MAX
    }
}

mod sealed {
    #[expect(
        unnameable_types,
        reason = "sealed-trait pattern: Sealed is intentionally unnameable outside this crate so the public extension trait cannot be implemented downstream"
    )]
    pub trait Sealed {}
    impl Sealed for std::time::SystemTime {}
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn epoch_has_fixed_millisecond_width() {
        let epoch = EcmaScript::try_from(SystemTime::UNIX_EPOCH).unwrap();

        assert_eq!(epoch.to_string(), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn millisecond_component_is_rendered() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_millis(10_123_456);
        let formatted = EcmaScript::try_from(at).unwrap();

        assert_eq!(formatted.to_string(), "1970-01-01T02:48:43.456Z");
    }

    #[test]
    fn sub_millisecond_precision_is_truncated_not_rounded() {
        let at = SystemTime::UNIX_EPOCH + Duration::new(8, 999_999_999);
        let formatted = EcmaScript::try_from(at).unwrap();

        assert_eq!(formatted.to_string(), "1970-01-01T00:00:08.999Z");
    }

    #[test]
    fn output_width_is_constant_regardless_of_fraction() {
        let whole = EcmaScript::try_from(SystemTime::UNIX_EPOCH).unwrap();
        let fractional =
            EcmaScript::try_from(SystemTime::UNIX_EPOCH + Duration::from_micros(1)).unwrap();

        assert_eq!(whole.to_string().len(), fractional.to_string().len());
        assert_eq!(fractional.to_string(), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn before_epoch_in_range_is_not_saturated() {
        let before = SystemTime::UNIX_EPOCH - Duration::from_secs(1);

        assert_eq!(
            before.display_ecmascript().to_string(),
            "1969-12-31T23:59:59.000Z"
        );
    }

    #[test]
    fn out_of_range_future_saturates_to_max() {
        let overflow = SystemTime::try_from(Timestamp::MAX).unwrap() + Duration::from_hours(24);

        assert_eq!(
            overflow.display_ecmascript().to_string(),
            EcmaScript::MAX.to_string()
        );
    }

    #[test]
    fn out_of_range_conversion_is_rejected() {
        let overflow = SystemTime::try_from(Timestamp::MAX).unwrap() + Duration::from_hours(24);

        EcmaScript::try_from(overflow)
            .expect_err("instants beyond the representable range must be rejected");
    }

    #[test]
    fn boundary_selection_follows_epoch_side() {
        assert_eq!(out_of_range_boundary(true), Timestamp::MIN);
        assert_eq!(out_of_range_boundary(false), Timestamp::MAX);
    }

    #[test]
    fn unix_epoch_constant_renders_at_epoch() {
        assert_eq!(
            EcmaScript::UNIX_EPOCH.to_string(),
            "1970-01-01T00:00:00.000Z"
        );
    }
}
