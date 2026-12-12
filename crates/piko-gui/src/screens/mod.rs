//! The screens that read the system. Each one receives the system once it is read, and reads
//! what it shows on a worker thread.

pub(crate) mod groups;
pub(crate) mod history;
pub(crate) mod home;
pub(crate) mod installed;
pub(crate) mod keys;
pub(crate) mod merge;
pub(crate) mod repositories;
pub(crate) mod search;
pub(crate) mod updates;
