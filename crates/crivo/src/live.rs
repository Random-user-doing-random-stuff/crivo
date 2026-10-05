//! A value that is read on every query and occasionally replaced as a whole.

use std::sync::{Arc, PoisonError, RwLock};

/// Readers get a cheap snapshot (`Arc`); a writer builds the next value off
/// to the side and swaps it in. The lock is only held to clone or replace
/// the `Arc`, never while building or using the value.
pub struct Live<T>(Arc<RwLock<Arc<T>>>);

impl<T> Live<T> {
    pub fn new(value: T) -> Self {
        Self(Arc::new(RwLock::new(Arc::new(value))))
    }

    pub fn get(&self) -> Arc<T> {
        // A panic while holding the lock cannot leave a half-written Arc.
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn replace(&self, value: T) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(value);
    }
}

impl<T> Clone for Live<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Default> Default for Live<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}
