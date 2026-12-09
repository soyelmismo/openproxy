//! RAII zeroization guards for ZDR (Zero Data Retention) unary execution paths.
//!
//! Dropping a guard with `enabled == true` wipes its payload even when an async
//! function returns early via `?` or its future is cancelled mid-`.await`.

use std::ops::{Deref, DerefMut};

use openproxy_types::{CoreError, Result};

/// Always-populated RAII guard that runs `zeroize(&mut inner)` on `Drop` when
/// `enabled` is true.
pub(crate) struct ZeroizeGuard<T, F: FnMut(&mut T)> {
    inner: T,
    zeroize: F,
    enabled: bool,
}

impl<T, F: FnMut(&mut T)> ZeroizeGuard<T, F> {
    pub(crate) fn new(inner: T, enabled: bool, zeroize: F) -> Self {
        Self {
            inner,
            zeroize,
            enabled,
        }
    }

    pub(crate) fn zeroize_now(&mut self) {
        if self.enabled {
            (self.zeroize)(&mut self.inner);
        }
    }
}

impl<T, F: FnMut(&mut T)> Deref for ZeroizeGuard<T, F> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<T, F: FnMut(&mut T)> DerefMut for ZeroizeGuard<T, F> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl<T, F: FnMut(&mut T)> Drop for ZeroizeGuard<T, F> {
    fn drop(&mut self) {
        if self.enabled {
            (self.zeroize)(&mut self.inner);
        }
    }
}

/// Transferable RAII guard that zeroizes its value on `Drop` if not explicitly
/// disarmed via [`Self::take`] (e.g. when a downstream `await` fails or is
/// cancelled before returning a response to the caller).
pub(crate) struct ZeroizeOnDrop<T, F: FnMut(&mut T)> {
    inner: Option<T>,
    zeroize: F,
    enabled: bool,
}

impl<T, F: FnMut(&mut T)> ZeroizeOnDrop<T, F> {
    pub(crate) fn new(value: T, enabled: bool, zeroize: F) -> Self {
        Self {
            inner: Some(value),
            zeroize,
            enabled,
        }
    }

    pub(crate) fn as_ref(&self) -> Option<&T> {
        self.inner.as_ref()
    }

    pub(crate) fn as_mut(&mut self) -> Option<&mut T> {
        self.inner.as_mut()
    }

    pub(crate) fn take(mut self) -> Result<T> {
        self.inner
            .take()
            .ok_or_else(|| CoreError::Internal("zdr guard already consumed".into()))
    }
}

impl<T, F: FnMut(&mut T)> Drop for ZeroizeOnDrop<T, F> {
    fn drop(&mut self) {
        if self.enabled
            && let Some(ref mut val) = self.inner
        {
            (self.zeroize)(val);
        }
    }
}

/// Zeroize both keys and values of a `Vec<(String, String)>` (e.g. multipart form fields).
pub(crate) fn zeroize_string_pairs(pairs: &mut Vec<(String, String)>) {
    for (k, v) in pairs.iter_mut() {
        openproxy_types::zdr::zeroize_string(k);
        openproxy_types::zdr::zeroize_string(v);
    }
    pairs.clear();
}

/// Zeroize a `Bytes` buffer in place if uniquely owned.
pub(crate) fn zeroize_bytes(buf: &mut bytes::Bytes) {
    let _ = openproxy_types::zdr::zeroize_bytes_if_unique(buf);
}

/// Zeroize an `f32` slice in place (e.g. embedding vectors or audio samples).
pub(crate) fn zeroize_f32_slice(slice: &mut [f32]) {
    use zeroize::Zeroize as _;
    slice.zeroize();
}
