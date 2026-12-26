// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads values that libxbps keeps in dictionaries.

use crate::sys::Object;
use std::ffi::CStr;

impl<'h> Object<'h> {
    /// The text at `key`, unless it is missing or empty.
    #[must_use]
    pub fn text_at(&self, key: &CStr) -> Option<String> {
        self.get(key)?.text().filter(|text| !text.is_empty())
    }

    /// The elements of the array at `key`.
    #[must_use]
    pub fn items_at(&self, key: &CStr) -> Vec<Object<'h>> {
        self.get(key).map_or_else(Vec::new, |array| array.items())
    }

    /// The texts of the array at `key`.
    #[must_use]
    pub fn texts_at(&self, key: &CStr) -> Vec<String> {
        self.items_at(key).iter().filter_map(Object::text).collect()
    }
}
