//! Tarve's `store()`: state whose changes re-render the windows. `Store<T>` is shared on the UI
//! thread; `set`/`update` repaint every window (coalesced to one paint per message-loop turn),
//! as a store write re-rendered the original's views.

use std::cell::{Ref, RefCell};
use std::rc::Rc;

use super::window::invalidate_all;

pub struct Store<T>(Rc<RefCell<T>>);

impl<T> Clone for Store<T> {
    fn clone(&self) -> Self {
        Store(self.0.clone())
    }
}

impl<T: Default> Default for Store<T> {
    fn default() -> Self {
        Store::new(T::default())
    }
}

impl<T> Store<T> {
    pub fn new(value: T) -> Store<T> {
        Store(Rc::new(RefCell::new(value)))
    }

    /// Reads the value.
    pub fn get(&self) -> Ref<'_, T> {
        self.0.borrow()
    }

    /// Reads through `f`.
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.0.borrow())
    }

    /// Replaces the value and repaints.
    pub fn set(&self, value: T) {
        *self.0.borrow_mut() = value;
        invalidate_all();
    }

    /// Changes the value in place and repaints.
    pub fn update<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let r = f(&mut self.0.borrow_mut());
        invalidate_all();
        r
    }

    /// Changes the value and repaints only if it changed.
    pub fn update_if_changed(&self, f: impl FnOnce(&mut T))
    where
        T: Clone + PartialEq,
    {
        let changed = {
            let mut v = self.0.borrow_mut();
            let before = v.clone();
            f(&mut v);
            *v != before
        };
        if changed {
            invalidate_all();
        }
    }
}

impl<T: Copy> Store<T> {
    pub fn value(&self) -> T {
        *self.0.borrow()
    }
}
