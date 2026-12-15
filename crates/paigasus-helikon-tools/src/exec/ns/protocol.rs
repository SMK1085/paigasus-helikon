//! The frames on the control socket, the init configuration and the status record.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::step::{SandboxStep, StepError};

/// The protocol version.
pub(crate) const PROTOCOL: u32 = 2;
/// The magic string in the `Hello` frame.
pub(crate) const MAGIC: &str = "helikon-sandbox-init";
/// The largest body of a frame, in bytes (4 MiB).
pub(crate) const MAX_FRAME: usize = 4 << 20;
/// The one byte that the worker sends after `Ready`.
pub(crate) const GO: u8 = 0x01;

/// An error in a frame.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProtocolError {
    /// The body is larger than [`MAX_FRAME`].
    #[error("frame of {0} bytes is over the limit")]
    TooLarge(usize),
    /// The body is not valid JSON for the type.
    #[error("frame body is not valid: {0}")]
    Json(#[from] serde_json::Error),
    /// The magic string is wrong.
    #[error("wrong magic")]
    Magic,
    /// The protocol version is not [`PROTOCOL`].
    #[error("wrong protocol version {0}")]
    Version(u32),
}

/// The first frame, from the init process to the worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Hello {
    pub(crate) magic: String,
    pub(crate) protocol: u32,
}

impl Hello {
    /// The `Hello` that this build sends.
    pub(crate) fn current() -> Self {
        Self {
            magic: MAGIC.to_owned(),
            protocol: PROTOCOL,
        }
    }

    /// Check the magic string and the protocol version.
    pub(crate) fn check(&self) -> Result<(), ProtocolError> {
        if self.magic != MAGIC {
            return Err(ProtocolError::Magic);
        }
        if self.protocol != PROTOCOL {
            return Err(ProtocolError::Version(self.protocol));
        }
        Ok(())
    }
}

/// The resource limits that the command child sets before `execve`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RlimitsWire {
    pub(crate) cpu_seconds: Option<u64>,
    pub(crate) file_size_bytes: Option<u64>,
    pub(crate) address_space_bytes: Option<u64>,
}

/// The parameters of a probe run.
///
/// PID 1 reads them only after `Go`, when all setup steps are done. It then does the checks
/// before the command. The setup does not depend on them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProbeWire {
    /// The path of the canary file, as bytes.
    pub(crate) canary: Vec<u8>,
}

/// What the checks of a probe found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProbeOutcome {
    /// The interfaces other than `lo`.
    pub(crate) down_interfaces: Vec<String>,
}

/// The reply of a probe run: one JSON line on the stdout of PID 1.
pub(crate) type ProbeReply = Result<ProbeOutcome, Failed>;

/// The configuration frame, from the worker to the init process.
///
/// Paths and environment entries are byte arrays. A non-UTF-8 value passes unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InitConfig {
    pub(crate) protocol: u32,
    pub(crate) command: Vec<u8>,
    pub(crate) fixed_env: Vec<(Vec<u8>, Vec<u8>)>,
    pub(crate) rootfs_dir: Vec<u8>,
    pub(crate) workspace: Vec<u8>,
    pub(crate) file_binds: Vec<(Vec<u8>, Vec<u8>)>,
    pub(crate) tmp_size_bytes: u64,
    pub(crate) listener_port: u16,
    pub(crate) max_relay_connections: u32,
    pub(crate) max_processes: u64,
    pub(crate) max_open_files: u64,
    pub(crate) rlimits: RlimitsWire,
    pub(crate) outer_uid: u32,
    pub(crate) outer_gid: u32,
    pub(crate) probe: Option<ProbeWire>,
}

impl InitConfig {
    /// Check the protocol version.
    pub(crate) fn check(&self) -> Result<(), ProtocolError> {
        if self.protocol != PROTOCOL {
            return Err(ProtocolError::Version(self.protocol));
        }
        Ok(())
    }
}

/// The success reply of the init process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Ready {
    pub(crate) proc_available: bool,
    pub(crate) landlock_abi: u8,
    pub(crate) tcp_port_rule: bool,
    pub(crate) nproc_scoped: bool,
}

/// The failure reply of the init process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Failed {
    pub(crate) step: SandboxStep,
    pub(crate) errno: Option<i32>,
    pub(crate) detail: String,
}

impl From<StepError> for Failed {
    fn from(e: StepError) -> Self {
        Self {
            step: e.step,
            errno: e.errno,
            detail: e.detail,
        }
    }
}

impl From<Failed> for StepError {
    fn from(e: Failed) -> Self {
        Self {
            step: e.step,
            errno: e.errno,
            detail: e.detail,
        }
    }
}

/// The reply of the init process to the configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum InitMsg {
    Ready(Ready),
    Failed(Failed),
}

/// Encode a frame: a `u32` big-endian length, then the JSON body.
pub(crate) fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtocolError> {
    let body = serde_json::to_vec(msg)?;
    if body.len() > MAX_FRAME {
        return Err(ProtocolError::TooLarge(body.len()));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Read the body length from a frame header and refuse a length over [`MAX_FRAME`].
pub(crate) fn frame_len(header: [u8; 4]) -> Result<usize, ProtocolError> {
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err(ProtocolError::TooLarge(len));
    }
    Ok(len)
}

/// Decode the JSON body of a frame (without the length header).
pub(crate) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, ProtocolError> {
    if body.len() > MAX_FRAME {
        return Err(ProtocolError::TooLarge(body.len()));
    }
    Ok(serde_json::from_slice(body)?)
}

/// The exit status of the command, as stage 1 reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusRecord {
    /// The command exited with this code.
    Exited(u8),
    /// A signal ended the command.
    Signaled(i32),
}

/// The exit code for a status record that is not valid.
const INVALID_STATUS: StatusRecord = StatusRecord::Exited(125);

/// Encode the status record: the kind byte, then the value as little-endian `i32`.
pub(crate) fn encode_status(kind: u8, value: i32) -> [u8; 5] {
    let mut out = [0u8; 5];
    out[0] = kind;
    out[1..].copy_from_slice(&value.to_le_bytes());
    out
}

/// Validate a status record. Anything that is not valid gives `Exited(125)`.
///
/// An empty read ("no record") is not handled here. Stage 1 handles it.
pub(crate) fn validate_status(bytes: &[u8]) -> StatusRecord {
    let Ok(rec) = <[u8; 5]>::try_from(bytes) else {
        return INVALID_STATUS;
    };
    let value = i32::from_le_bytes([rec[1], rec[2], rec[3], rec[4]]);
    match rec[0] {
        0 => match u8::try_from(value) {
            Ok(code) => StatusRecord::Exited(code),
            Err(_) => INVALID_STATUS,
        },
        1 => {
            let stop = [libc::SIGSTOP, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU];
            if (1..=64).contains(&value) && !stop.contains(&value) {
                StatusRecord::Signaled(value)
            } else {
                INVALID_STATUS
            }
        }
        _ => INVALID_STATUS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_config() -> InitConfig {
        InitConfig {
            protocol: PROTOCOL,
            command: b"echo hi".to_vec(),
            fixed_env: vec![(b"K".to_vec(), b"V".to_vec())],
            rootfs_dir: b"/rootfs".to_vec(),
            workspace: b"/work".to_vec(),
            file_binds: vec![(b"/a".to_vec(), b"/b".to_vec())],
            tmp_size_bytes: 1 << 20,
            listener_port: 3128,
            max_relay_connections: 64,
            max_processes: 512,
            max_open_files: 1024,
            rlimits: RlimitsWire::default(),
            outer_uid: 1001,
            outer_gid: 1001,
            probe: None,
        }
    }

    #[test]
    fn frame_round_trip() {
        let cfg = sample_config();
        let frame = encode(&cfg).unwrap();
        let len = frame_len(frame[..4].try_into().unwrap()).unwrap();
        assert_eq!(len, frame.len() - 4);
        let back: InitConfig = decode(&frame[4..]).unwrap();
        assert_eq!(back, cfg);

        let msg = InitMsg::Failed(Failed {
            step: SandboxStep::Tmp,
            errno: Some(28),
            detail: "no space".into(),
        });
        let back: InitMsg = decode(&encode(&msg).unwrap()[4..]).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn frame_over_4_mib_is_refused() {
        let mut cfg = sample_config();
        cfg.command = vec![b'a'; MAX_FRAME];
        assert!(matches!(encode(&cfg), Err(ProtocolError::TooLarge(_))));

        let header = ((MAX_FRAME + 1) as u32).to_be_bytes();
        assert!(matches!(frame_len(header), Err(ProtocolError::TooLarge(_))));
        assert_eq!(
            frame_len((MAX_FRAME as u32).to_be_bytes()).unwrap(),
            MAX_FRAME
        );

        let body = vec![b' '; MAX_FRAME + 1];
        assert!(matches!(
            decode::<InitConfig>(&body),
            Err(ProtocolError::TooLarge(_))
        ));
    }

    #[test]
    fn config_carries_non_utf8_bytes() {
        let mut cfg = sample_config();
        cfg.fixed_env = vec![(b"\xff\xfe".to_vec(), b"\xfe\xff".to_vec())];
        cfg.rootfs_dir = b"/r\xff".to_vec();
        let back: InitConfig = decode(&encode(&cfg).unwrap()[4..]).unwrap();
        assert_eq!(back.fixed_env[0].0, b"\xff\xfe");
        assert_eq!(back.fixed_env[0].1, b"\xfe\xff");
        assert_eq!(back.rootfs_dir, b"/r\xff");
    }

    #[test]
    fn wrong_protocol_version_is_refused() {
        let mut cfg = sample_config();
        cfg.protocol = PROTOCOL + 1;
        let back: InitConfig = decode(&encode(&cfg).unwrap()[4..]).unwrap();
        assert!(matches!(back.check(), Err(ProtocolError::Version(3))));
        // This tests only `check()`. A real frame of protocol 1 has no `max_open_files`, so its
        // decode fails first, and the `Hello` check refuses a version mismatch before that.
        cfg.protocol = 1;
        let back: InitConfig = decode(&encode(&cfg).unwrap()[4..]).unwrap();
        assert!(matches!(back.check(), Err(ProtocolError::Version(1))));

        let mut hello = Hello::current();
        assert!(hello.check().is_ok());
        hello.protocol = 0;
        assert!(matches!(hello.check(), Err(ProtocolError::Version(0))));
        let bad = Hello {
            magic: "other".into(),
            protocol: PROTOCOL,
        };
        assert!(matches!(bad.check(), Err(ProtocolError::Magic)));
    }

    #[test]
    fn status_validation() {
        use StatusRecord::{Exited, Signaled};
        let cases: Vec<(u8, i32, StatusRecord)> = vec![
            (0, 0, Exited(0)),
            (0, 255, Exited(255)),
            (0, 256, Exited(125)),
            (0, -1, Exited(125)),
            (1, 9, Signaled(9)),
            (1, 0, Exited(125)),
            (1, 65, Exited(125)),
            (1, libc::SIGSTOP, Exited(125)),
            (1, libc::SIGTSTP, Exited(125)),
            (1, libc::SIGTTIN, Exited(125)),
            (1, libc::SIGTTOU, Exited(125)),
            (2, 0, Exited(125)),
        ];
        for (kind, value, want) in cases {
            assert_eq!(
                validate_status(&encode_status(kind, value)),
                want,
                "kind {kind} value {value}"
            );
        }
        assert_eq!(validate_status(&[0, 0, 0, 0]), Exited(125));
        assert_eq!(validate_status(&[0, 0, 0, 0, 0, 0]), Exited(125));
    }
}
