//! Backend enum + dispatch. Populated by SMA-316 Task D2.
pub(crate) mod chat;
pub(crate) mod cut_guard;
pub(crate) mod event;
pub(crate) mod inband;
pub(crate) mod responses;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod transport;
