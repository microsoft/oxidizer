// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Whole-second duration insertion contracts for the HTTP adapter.

use std::time::Duration;

use http_headers::FieldName;
use http_headers::headers::CacheControlOwned;

const FRACTIONAL: [Duration; 4] = [
    Duration::from_nanos(1),
    Duration::from_nanos(999_999_999),
    Duration::from_millis(2_500),
    Duration::new(u64::MAX, 1),
];

#[test]
fn invalid_duration_insertion_and_append_preserve_existing_headers() {
    use http::{HeaderMap, HeaderValue, header};
    use http_headers::sink::{FieldSink, FieldSinkExt, InsertErrorKind};

    let mut map = HeaderMap::new();
    map.append(header::CACHE_CONTROL, HeaderValue::from_static("public"));
    map.append(header::CACHE_CONTROL, HeaderValue::from_static("max-age=60"));
    map.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
    let original = map.clone();

    for duration in FRACTIONAL {
        let builder = CacheControlOwned::builder().public().max_age(duration);
        assert_eq!(
            map.set_cache_control(builder.clone()).unwrap_err().kind(),
            InsertErrorKind::InvalidValue
        );
        assert_eq!(map, original);
        assert_eq!(
            map.append_encoded(&FieldName::CacheControl, builder).unwrap_err().kind(),
            InsertErrorKind::InvalidValue
        );
        assert_eq!(map, original);
        assert_eq!(
            map.set_access_control_max_age_duration(duration).unwrap_err().kind(),
            InsertErrorKind::InvalidValue
        );
        assert_eq!(map, original);
    }

    for seconds in [0, 2, u64::MAX] {
        let duration = Duration::from_secs(seconds);
        map.set_access_control_max_age_duration(duration).unwrap();
        assert_eq!(map[header::ACCESS_CONTROL_MAX_AGE].as_bytes(), seconds.to_string().as_bytes());
        map.set_cache_control(CacheControlOwned::builder().max_age(duration)).unwrap();
        assert_eq!(map[header::CACHE_CONTROL].as_bytes(), format!("max-age={seconds}").as_bytes());
    }
}
