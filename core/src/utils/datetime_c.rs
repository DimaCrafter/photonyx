use crate::c::{c_deinit, c_init_str, c_str};
use bindings::c::disown;
use chrono::{DateTime, Utc};

pub const CURRENT_DATE_C: *mut chrono::DateTime<Utc> = std::ptr::without_provenance_mut(usize::MAX);

#[no_mangle]
pub extern "C" fn datetime_from_micros(timestamp: i64) -> *mut DateTime<Utc> {
    return disown(DateTime::from_timestamp_micros(timestamp).unwrap());
}

#[no_mangle]
pub unsafe extern "C" fn datetime_deinit(value: *mut DateTime<Utc>) {
    if value.is_null() || value == CURRENT_DATE_C {
        return;
    }

    c_deinit(value);
}

/// `YYYY-MM-DD HH:MM:SS[.ffffff]` in UTC
#[no_mangle]
pub unsafe extern "C" fn datetime_to_string(value: *const DateTime<Utc>) -> c_str {
    return c_init_str(resolve(value).format("%Y-%m-%d %H:%M:%S%.f").to_string());
}

/// `YYYY-MM-DDTHH:MM:SS[.ffffff]Z`
#[no_mangle]
pub unsafe extern "C" fn datetime_to_iso(value: *const DateTime<Utc>) -> c_str {
    return c_init_str(resolve(value).format("%Y-%m-%dT%H:%M:%S%.fZ").to_string());
}

unsafe fn resolve(value: *const DateTime<Utc>) -> DateTime<Utc> {
    if value == CURRENT_DATE_C {
        return Utc::now();
    }

    return *value;
}

#[no_mangle]
pub unsafe extern "C" fn datetime_to_micros(value: *const DateTime<Utc>) -> i64 {
    if value == CURRENT_DATE_C {
        return Utc::now().timestamp_micros();
    }

    return (*value).timestamp_micros();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::c::c_string;

    #[test]
    fn iso() {
        let to_iso = |micros| unsafe {
            let value = DateTime::from_timestamp_micros(micros).unwrap();
            c_string(datetime_to_iso(&value))
        };

        assert_eq!(to_iso(1_600_000_000_000_000), "2020-09-13T12:26:40Z");
        assert_eq!(to_iso(1_600_000_000_500_000), "2020-09-13T12:26:40.500Z");
    }
}
