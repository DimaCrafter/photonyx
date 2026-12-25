use std::ptr::null;

use crate::c::{c_deinit, c_init, c_init_str, c_str, c_string, c_unwrap};
use bindings::c::StringRef;
use json::{number::Number, JsonValue};

/// Returns null when the key is absent
#[no_mangle]
pub unsafe extern "C" fn json_get(obj: &JsonValue, key: c_str) -> *const JsonValue {
    let key = c_string(key);
    if obj.has_key(&key) {
        return &obj[key.as_str()];
    }

    return null();
}

/// Returns null when `value` is not an array or the index is out of bounds
#[no_mangle]
pub extern "C" fn json_at(value: &JsonValue, index: usize) -> *const JsonValue {
    match value {
        JsonValue::Array(items) => items.get(index).map_or(null(), |item| item as *const _),
        _ => null(),
    }
}

#[no_mangle]
pub extern "C" fn json_len(value: &JsonValue) -> usize {
    value.len()
}

#[no_mangle]
pub extern "C" fn json_clone(value: &JsonValue) -> *mut JsonValue {
    c_init(|| value.clone())
}

/// The string stays owned by `value` and is not null-terminated
#[no_mangle]
pub extern "C" fn json_as_str_ref(value: &JsonValue, len: &mut usize) -> *const u8 {
    match value.as_str() {
        Some(value_str) => {
            *len = value_str.len();
            value_str.as_ptr()
        }
        None => null(),
    }
}

#[repr(u8)]
pub enum JsonKind {
    Null,
    Bool,
    Number,
    String,
    Array,
    Object,
}

#[no_mangle]
pub extern "C" fn json_kind(value: &JsonValue) -> JsonKind {
    return match value {
        JsonValue::Null => JsonKind::Null,
        JsonValue::Boolean(_) => JsonKind::Bool,
        JsonValue::Number(_) => JsonKind::Number,
        JsonValue::Short(_) | JsonValue::String(_) => JsonKind::String,
        JsonValue::Array(_) => JsonKind::Array,
        JsonValue::Object(_) => JsonKind::Object,
    };
}

#[no_mangle]
pub extern "C" fn json_is_null(value: &JsonValue) -> bool {
    value.is_null()
}

#[no_mangle]
pub extern "C" fn json_as_bool(value: &JsonValue, out: &mut bool) -> bool {
    write_some(value.as_bool(), out)
}

#[no_mangle]
pub extern "C" fn json_as_f64(value: &JsonValue, out: &mut f64) -> bool {
    write_some(value.as_f64(), out)
}

#[no_mangle]
pub extern "C" fn json_as_i64(value: &JsonValue, out: &mut i64) -> bool {
    write_some(as_integer(value).and_then(|int| int.try_into().ok()), out)
}

#[no_mangle]
pub extern "C" fn json_as_u64(value: &JsonValue, out: &mut u64) -> bool {
    write_some(as_integer(value).and_then(|int| int.try_into().ok()), out)
}

fn write_some<T>(value: Option<T>, out: &mut T) -> bool {
    match value {
        Some(value) => {
            *out = value;
            true
        }
        None => false,
    }
}

// `JsonValue::as_i64` and `as_u64` reject numbers with an exponent, such as `1e3`
fn as_integer(value: &JsonValue) -> Option<i128> {
    let number = value.as_number().filter(|number| !number.is_nan())?;
    let (positive, mantissa, exponent) = number.as_parts();
    if mantissa == 0 {
        return Some(0);
    }

    let mantissa = mantissa as i128;
    let power = 10i128.checked_pow(exponent.unsigned_abs() as u32)?;
    let int = if exponent >= 0 {
        mantissa.checked_mul(power)?
    } else if mantissa % power == 0 {
        mantissa / power
    } else {
        return None;
    };

    Some(if positive { int } else { -int })
}

#[no_mangle]
pub extern "C" fn json_new_object() -> *mut JsonValue {
    c_init(JsonValue::new_object)
}

#[no_mangle]
pub unsafe extern "C" fn json_set(obj: &mut JsonValue, key: c_str, value: *mut JsonValue) -> bool {
    return obj.insert(&c_string(key), c_unwrap(value)).is_ok();
}

#[no_mangle]
pub extern "C" fn json_dump(value: &JsonValue) -> c_str {
    c_init_str(value.dump())
}

#[no_mangle]
pub extern "C" fn json_dump_pretty(value: &JsonValue, ident: u16) -> c_str {
    c_init_str(value.pretty(ident))
}

#[no_mangle]
pub extern "C" fn json_new_array() -> *mut JsonValue {
    c_init(JsonValue::new_array)
}

#[no_mangle]
pub unsafe extern "C" fn json_push(list: &mut JsonValue, value: *mut JsonValue) -> bool {
    return list.push(c_unwrap(value)).is_ok();
}

#[no_mangle]
pub extern "C" fn json_new_null() -> *mut JsonValue {
    c_init(|| JsonValue::Null)
}

#[no_mangle]
pub extern "C" fn json_new_number(value: f64) -> *mut JsonValue {
    c_init(|| JsonValue::from(value))
}

#[no_mangle]
pub extern "C" fn json_new_integer(positive: bool, magnitude: u64) -> *mut JsonValue {
    c_init(|| JsonValue::Number(Number::from_parts(positive, magnitude, 0)))
}

#[no_mangle]
pub extern "C" fn json_new_bool(value: bool) -> *mut JsonValue {
    c_init(|| JsonValue::from(value))
}

#[no_mangle]
pub unsafe extern "C" fn json_new_str(value: StringRef) -> *mut JsonValue {
    c_init(|| JsonValue::from(value.to_string_lossy()))
}

#[no_mangle]
pub unsafe extern "C" fn json_drop(value: *mut JsonValue) {
    c_deinit(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(raw: &str) -> Option<i128> {
        as_integer(&json::parse(raw).unwrap())
    }

    #[test]
    fn string_keeps_zero_byte() {
        let value = unsafe { c_unwrap(json_new_str("a\0b".into())) };
        assert_eq!(value.as_str(), Some("a\0b"));
        assert_eq!(value.dump(), "\"a\\u0000b\"");
    }

    #[test]
    fn integers() {
        assert_eq!(int("12"), Some(12));
        assert_eq!(int("-12"), Some(-12));
        assert_eq!(int("1e3"), Some(1000));
        assert_eq!(int("12.0"), Some(12));
        assert_eq!(int("0e999"), Some(0));
        assert_eq!(int("18446744073709551615"), Some(u64::MAX as i128));
        assert_eq!(int("1.5"), None);
        assert_eq!(int("1e300"), None);
        assert_eq!(int("1e-300"), None);
        assert_eq!(int("\"12\""), None);
        assert_eq!(as_integer(&JsonValue::from(f64::NAN)), None);
        assert_eq!(as_integer(&JsonValue::from(1000.0)), Some(1000));
    }

    #[test]
    fn integer_bounds() {
        let (mut signed, mut unsigned) = (0, 0);
        let max = json::parse("18446744073709551615").unwrap();
        assert!(json_as_u64(&max, &mut unsigned) && unsigned == u64::MAX);
        assert!(!json_as_i64(&max, &mut signed));

        let min = json::parse("-9223372036854775808").unwrap();
        assert!(json_as_i64(&min, &mut signed) && signed == i64::MIN);
        assert!(!json_as_u64(&min, &mut unsigned));
    }
}
