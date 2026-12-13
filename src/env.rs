use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};

/// A set of environment variables: a snapshot of this process's, or one built for a child.
/// The action edits its snapshot instead of its own environment, and hands each child an
/// explicit copy.
#[derive(Debug, Clone, Default)]
pub struct Env(BTreeMap<OsString, OsString>);

impl Env {
    pub fn from_process() -> Self {
        Self(std::env::vars_os().collect())
    }

    /// The value of `key`, if it is set and valid UTF-8.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(OsStr::new(key))?.to_str()
    }

    pub fn get_os(&self, key: &str) -> Option<&OsStr> {
        self.0.get(OsStr::new(key)).map(OsString::as_os_str)
    }

    pub fn insert(&mut self, key: impl Into<OsString>, value: impl Into<OsString>) {
        self.0.insert(key.into(), value.into());
    }

    pub fn remove(&mut self, key: &str) {
        self.0.remove(OsStr::new(key));
    }

    /// Keep only the variables whose name passes `keep`.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.0.retain(|key, _| keep(&key.to_string_lossy()));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&OsString, &OsString)> {
        self.0.iter()
    }
}

impl<K: Into<OsString>, V: Into<OsString>> FromIterator<(K, V)> for Env {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        Self(iter.into_iter().map(|(k, v)| (k.into(), v.into())).collect())
    }
}
