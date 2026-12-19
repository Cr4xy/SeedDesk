//! What the root controller and the spawner both read and speak: the bounded
//! framing of their socket messages, the socket UAPI it needs, and the host's
//! launch mode record.
//!
//! The spawner has no runtime dependency outside the standard library, and
//! this crate keeps it so: it uses nothing else either. The spawner's fixed
//! build compiles it with the spawner's own recipe (`root/scripts/host_spawner.py`).
pub mod frame;
pub mod launch_mode;
pub mod sys_socket;
