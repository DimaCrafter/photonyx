use std::{collections::HashMap, ffi::c_void, fmt};

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalStatus {
    /// The value was found and the fingerprint matches
    Found = 0,
    /// There is no value under this key
    Missing = 1,
    /// There is a value, but it was stored with another type fingerprint
    Mismatch = 2,
}

pub type LocalDestroy = extern "C" fn(*mut c_void);

struct Local {
    ptr: *mut c_void,
    destroy: Option<LocalDestroy>,
    fingerprint: u64,
}

impl Drop for Local {
    fn drop(&mut self) {
        if let Some(destroy) = self.destroy.take() {
            destroy(self.ptr);
        }
    }
}

#[derive(Default)]
pub struct Locals {
    map: HashMap<String, Local>,
}

impl Locals {
    pub fn new() -> Self {
        return Locals {
            map: HashMap::new(),
        };
    }

    pub fn set(
        &mut self,
        key: &str,
        fingerprint: u64,
        ptr: *mut c_void,
        destroy: Option<LocalDestroy>,
    ) {
        self.map.insert(
            key.to_owned(),
            Local {
                ptr,
                destroy,
                fingerprint,
            },
        );
    }

    /// The pointer stays valid until the next `set` or `remove` of the same key
    pub fn get(&self, key: &str, fingerprint: u64) -> (*mut c_void, LocalStatus) {
        let Some(local) = self.map.get(key) else {
            return (std::ptr::null_mut(), LocalStatus::Missing);
        };

        if local.fingerprint != fingerprint {
            return (std::ptr::null_mut(), LocalStatus::Mismatch);
        }

        return (local.ptr, LocalStatus::Found);
    }

    /// Returns `false` when there was nothing to remove
    pub fn remove(&mut self, key: &str) -> bool {
        return self.map.remove(key).is_some();
    }

    pub fn fingerprint_of(&self, key: &str) -> Option<u64> {
        return self.map.get(key).map(|local| local.fingerprint);
    }
}

impl fmt::Debug for Locals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.debug_list().entries(self.map.keys()).finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The value is a pointer to a counter, so each test counts its own destroys
    extern "C" fn count_destroy(ptr: *mut c_void) {
        let counter = unsafe { &*(ptr as *const AtomicUsize) };
        counter.fetch_add(1, Ordering::SeqCst);
    }

    fn counter() -> &'static AtomicUsize {
        return Box::leak(Box::new(AtomicUsize::new(0)));
    }

    fn as_ptr(counter: &'static AtomicUsize) -> *mut c_void {
        return counter as *const AtomicUsize as *mut c_void;
    }

    #[test]
    fn get_returns_stored_pointer() {
        let counter = counter();
        let mut locals = Locals::new();
        locals.set("auth.user.v1", 7, as_ptr(counter), Some(count_destroy));

        let (ptr, status) = locals.get("auth.user.v1", 7);
        assert_eq!(status, LocalStatus::Found);
        assert_eq!(ptr, as_ptr(counter));
    }

    #[test]
    fn missing_key() {
        let locals = Locals::new();
        let (ptr, status) = locals.get("auth.user.v1", 7);
        assert_eq!(status, LocalStatus::Missing);
        assert!(ptr.is_null());
    }

    #[test]
    fn fingerprint_mismatch_hides_value() {
        let counter = counter();
        let mut locals = Locals::new();
        locals.set("auth.user.v1", 7, as_ptr(counter), Some(count_destroy));

        let (ptr, status) = locals.get("auth.user.v1", 8);
        assert_eq!(status, LocalStatus::Mismatch);
        assert!(ptr.is_null());
        assert_eq!(locals.fingerprint_of("auth.user.v1"), Some(7));
        assert_eq!(counter.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn overwrite_destroys_previous_value() {
        let first = counter();
        let second = counter();
        let mut locals = Locals::new();
        locals.set("k", 1, as_ptr(first), Some(count_destroy));
        locals.set("k", 1, as_ptr(second), Some(count_destroy));

        assert_eq!(first.load(Ordering::SeqCst), 1);
        assert_eq!(second.load(Ordering::SeqCst), 0);
        assert_eq!(locals.get("k", 1).0, as_ptr(second));
    }

    #[test]
    fn remove_destroys_value_once() {
        let counter = counter();
        let mut locals = Locals::new();
        locals.set("k", 1, as_ptr(counter), Some(count_destroy));

        assert!(locals.remove("k"));
        assert!(!locals.remove("k"));
        assert_eq!(counter.load(Ordering::SeqCst), 1);

        drop(locals);
        assert_eq!(counter.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn drop_destroys_every_value_once() {
        let a = counter();
        let b = counter();
        let mut locals = Locals::new();
        locals.set("a", 1, as_ptr(a), Some(count_destroy));
        locals.set("b", 2, as_ptr(b), Some(count_destroy));

        drop(locals);
        assert_eq!(a.load(Ordering::SeqCst), 1);
        assert_eq!(b.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn value_without_destructor_is_not_touched() {
        let mut locals = Locals::new();
        locals.set("k", 1, 1usize as *mut c_void, None);
        drop(locals);
    }
}
