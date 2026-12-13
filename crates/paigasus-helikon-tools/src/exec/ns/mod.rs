//! The namespace mode of the OS sandbox (SMA-920).

// removed in Task 11
#![allow(dead_code)]

pub(crate) mod channel;
pub(crate) mod protocol;
pub(crate) mod relay;
pub(crate) mod seccomp;
pub(crate) mod step;
pub(crate) mod syscalls;
