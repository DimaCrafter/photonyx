use std::fmt::Debug;

#[repr(C)]
#[derive(Debug)]
/// Represents const fat pointer to `T`
pub struct Slice<T> {
    ptr: *const T,
    len: usize,
}

impl<T> Slice<T> {
    pub const fn null() -> Slice<T> {
        Slice {
            ptr: std::ptr::null(),
            len: 0,
        }
    }

    pub fn for_vec(value: &Vec<T>) -> Slice<T> {
        Slice {
            ptr: value.as_ptr(),
            len: value.len(),
        }
    }

    /// # Safety
    /// The slice must point to `len` valid items
    pub unsafe fn as_slice(&self) -> &[T] {
        if self.len == 0 {
            return &[];
        }

        return unsafe { std::slice::from_raw_parts(self.ptr, self.len) };
    }

    fn as_native(&self) -> &[T] {
        return unsafe { std::slice::from_raw_parts(self.ptr, self.len) };
    }
}

impl<S: AsRef<str>> From<S> for Slice<u8> {
    fn from(value: S) -> Self {
        Slice {
            ptr: value.as_ref().as_ptr(),
            len: value.as_ref().len(),
        }
    }
}

impl<'a, T> IntoIterator for &'a Slice<T> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        return self.as_native().iter();
    }
}

impl Slice<u8> {
    pub unsafe fn as_str_unchecked(&self) -> &str {
        return unsafe { std::str::from_utf8_unchecked(self.as_native()) };
    }
}

/// Borrowed string of any module language, `p.Str` in photonyx.zig.
/// UTF-8 is expected but not guaranteed.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct StringRef {
    ptr: *const u8,
    len: usize,
}

impl StringRef {
    /// # Safety
    /// The value must point to `len` readable bytes
    pub unsafe fn as_bytes(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }

        return unsafe { std::slice::from_raw_parts(self.ptr, self.len) };
    }

    /// Returns `None` when the bytes are not UTF-8
    ///
    /// # Safety
    /// See [StringRef::as_bytes]
    pub unsafe fn to_str(&self) -> Option<&str> {
        return std::str::from_utf8(unsafe { self.as_bytes() }).ok();
    }

    /// Replaces invalid sequences with U+FFFD
    ///
    /// # Safety
    /// See [StringRef::as_bytes]
    pub unsafe fn to_string_lossy(&self) -> String {
        return String::from_utf8_lossy(unsafe { self.as_bytes() }).into_owned();
    }
}

impl From<&str> for StringRef {
    fn from(value: &str) -> Self {
        return StringRef {
            ptr: value.as_ptr(),
            len: value.len(),
        };
    }
}

/// [StringRef] or nothing (null `ptr`), `p.OptStr` in photonyx.zig
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct OptStringRef {
    ptr: *const u8,
    len: usize,
}

impl OptStringRef {
    pub fn get(&self) -> Option<StringRef> {
        if self.ptr.is_null() {
            return None;
        }

        return Some(StringRef {
            ptr: self.ptr,
            len: self.len,
        });
    }
}

impl From<Option<&str>> for OptStringRef {
    fn from(value: Option<&str>) -> Self {
        return match value {
            Some(value) => OptStringRef {
                ptr: value.as_ptr(),
                len: value.len(),
            },
            None => OptStringRef {
                ptr: std::ptr::null(),
                len: 0,
            },
        };
    }
}

#[inline]
pub fn disown<T: Sized>(value: T) -> *mut T {
    return Box::into_raw(Box::new(value));
}

#[inline]
pub unsafe fn own<T>(ptr: *mut T) -> Box<T> {
    return Box::from_raw(ptr);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_ref() {
        let invalid = StringRef {
            ptr: b"a\xff".as_ptr(),
            len: 2,
        };

        unsafe {
            assert_eq!(StringRef::from("a\0b").to_str(), Some("a\0b"));
            assert_eq!(StringRef::from("").to_str(), Some(""));
            assert_eq!(invalid.to_str(), None);
            assert_eq!(invalid.to_string_lossy(), "a\u{fffd}");
        }
    }

    #[test]
    fn opt_string_ref_tells_empty_from_missing() {
        assert!(OptStringRef::from(None).get().is_none());
        assert!(OptStringRef::from(Some("")).get().is_some());
    }
}
