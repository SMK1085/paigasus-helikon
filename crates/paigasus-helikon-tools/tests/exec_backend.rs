#![allow(missing_docs)]

use paigasus_helikon_tools::{
    ExecOutput, ExecRequest, Isolation, ResourceLimits, SandboxGuarantees,
};

#[test]
fn exec_request_new_sets_command() {
    let req = ExecRequest::new("ls -la");
    assert_eq!(req.command, "ls -la");
}

#[test]
fn resource_limits_default_is_all_none() {
    let l = ResourceLimits::default();
    assert_eq!(l.cpu_seconds, None);
    assert_eq!(l.file_size_bytes, None);
    assert_eq!(l.address_space_bytes, None);
}

#[test]
fn guarantees_struct_holds_axes_and_label() {
    let g = SandboxGuarantees::new(
        Isolation::OsKernel,
        Isolation::None,
        Isolation::OsKernel,
        "demo",
    );
    assert_eq!(g.filesystem, Isolation::OsKernel);
    assert_eq!(g.label, "demo");
    // ExecOutput is constructible and Clone.
    let o = ExecOutput::new("out".into(), String::new(), Some(0), false, false);
    assert_eq!(o.clone().stdout, "out");
}

use async_trait::async_trait;
use paigasus_helikon_core::{
    CancellationToken, HookRegistry, MemorySession, RunContext, Tool, ToolError, TracerHandle,
};
use paigasus_helikon_tools::{BashTool, ExecutionBackend};
use std::sync::Arc;

/// A backend that records the command and returns a canned output — proves
/// BashTool calls `run` and maps the result, with no real process.
struct MockBackend {
    seen: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl ExecutionBackend for MockBackend {
    async fn run(
        &self,
        req: paigasus_helikon_tools::ExecRequest,
    ) -> Result<paigasus_helikon_tools::ExecOutput, ToolError> {
        self.seen.lock().unwrap().push(req.command.clone());
        // `ExecOutput`/`SandboxGuarantees` are `#[non_exhaustive]`, so an
        // integration test (separate crate) must use the `::new(..)` constructors,
        // not struct literals.
        Ok(paigasus_helikon_tools::ExecOutput::new(
            "mocked".to_string(),
            String::new(),
            Some(0),
            false,
            false,
        ))
    }
    fn guarantees(&self) -> SandboxGuarantees {
        SandboxGuarantees::new(
            Isolation::OsKernel,
            Isolation::OsKernel,
            Isolation::OsKernel,
            "mock",
        )
    }
}

fn tool_ctx() -> paigasus_helikon_core::ToolContext<()> {
    RunContext::<()>::new(
        Arc::new(()),
        Arc::new(MemorySession::new()),
        HookRegistry::new(),
        TracerHandle::default(),
        CancellationToken::new(),
    )
    .to_tool_context()
}

#[tokio::test]
async fn bashtool_delegates_to_any_backend_unchanged() {
    let backend = Arc::new(MockBackend {
        seen: Default::default(),
    });
    let tool: BashTool = BashTool::new(backend.clone());
    let out = tool
        .invoke(&tool_ctx(), serde_json::json!({ "command": "echo hi" }))
        .await
        .unwrap();
    assert_eq!(out.content["stdout"], "mocked");
    // All ExecOutput fields are projected into the tool output, not just stdout.
    assert_eq!(out.content["exit_code"], 0);
    assert_eq!(out.content["timed_out"], false);
    assert_eq!(out.content["truncated"], false);
    assert_eq!(backend.seen.lock().unwrap().as_slice(), ["echo hi"]);
    // The backend's containment label is surfaced in the tool description.
    assert!(tool.description().contains("mock"));
}

/// Run one command through a `BashTool` over a mock backend.
///
/// Returns the result and the commands that the backend saw.
async fn run_with_lists(
    allow: Option<&[&str]>,
    deny: &[&str],
    command: &str,
) -> (Result<(), ToolError>, Vec<String>) {
    let backend = Arc::new(MockBackend {
        seen: Default::default(),
    });
    let mut builder = BashTool::builder(backend.clone()).deny_commands(deny.iter().copied());
    if let Some(allow) = allow {
        builder = builder.allow_commands(allow.iter().copied());
    }
    let tool: BashTool = builder.build();
    let result = tool
        .invoke(&tool_ctx(), serde_json::json!({ "command": command }))
        .await
        .map(|_| ());
    let seen = backend.seen.lock().unwrap().clone();
    (result, seen)
}

#[tokio::test]
async fn bash_allow_list_refuses_an_unread_form() {
    for line in [
        "echo $(env)",
        "echo `env`",
        "echo \"$(env)\"",
        "echo a; A=$(env)",
        "echo a; A=`env`",
        "X=$(env)",
    ] {
        let (result, seen) = run_with_lists(Some(&["echo"]), &[], line).await;
        assert!(matches!(result, Err(ToolError::Denied { .. })), "{line:?}");
        assert!(seen.is_empty(), "backend ran {line:?}");
    }
    let (result, seen) =
        run_with_lists(Some(&["bash", "echo"]), &[], "bash -c 'echo $(env)'").await;
    assert!(matches!(result, Err(ToolError::Denied { .. })));
    assert!(seen.is_empty());
    // On Windows, `cmd.exe` does not read `'` as a quote (SMA-1003).
    if cfg!(not(windows)) {
        let (result, seen) = run_with_lists(Some(&["echo"]), &[], "echo '$(env)'").await;
        assert!(result.is_ok());
        assert_eq!(seen, vec!["echo '$(env)'".to_string()]);
    }
    if cfg!(windows) {
        let (result, seen) = run_with_lists(Some(&["echo"]), &[], "echo ' & del x & '").await;
        assert!(matches!(result, Err(ToolError::Denied { .. })));
        assert!(seen.is_empty());
        let (result, seen) = run_with_lists(Some(&["echo"]), &[], "echo ok && echo b").await;
        assert!(result.is_ok());
        assert_eq!(seen, vec!["echo ok && echo b".to_string()]);
    }
    // A variable that is not on the safe list can change the program that runs.
    let (result, seen) = run_with_lists(Some(&["echo"]), &[], "echo ok; FOO=1").await;
    assert!(
        matches!(result, Err(ToolError::Denied { reason }) if reason.contains("the allow list cannot check"))
    );
    assert!(seen.is_empty());
    // `sudo` as a program has a shell that the list cannot check (SMA-1015). So
    // an entry `sudo` does not permit it.
    let (result, seen) = run_with_lists(Some(&["sudo"]), &[], "sudo -s").await;
    assert!(
        matches!(result, Err(ToolError::Denied { reason }) if reason.contains("the allow list cannot check"))
    );
    assert!(seen.is_empty());
    // The per-program reason comes first.
    let (result, _) = run_with_lists(Some(&["echo"]), &[], "rm x; echo $(y)").await;
    assert!(matches!(result, Err(ToolError::Denied { reason }) if reason.contains("`rm`")));
    // An `env` wrapper is refused even when `env` is listed.
    let (result, seen) = run_with_lists(Some(&["env"]), &[], "env").await;
    assert!(matches!(result, Err(ToolError::Denied { .. })));
    assert!(seen.is_empty());
}

#[tokio::test]
async fn bash_lists_apply_to_wrappers() {
    // (allow list, deny list, line, program named in the denial; None = permitted)
    type Case<'a> = (
        Option<&'a [&'a str]>,
        &'a [&'a str],
        &'a str,
        Option<&'a str>,
    );
    let cases: &[Case] = &[
        (Some(&["echo"]), &[], "echo 'id' | sudo -s", Some("sudo")),
        (Some(&["echo"]), &[], "echo a; env", Some("env")),
        (Some(&["grep"]), &[], "env | grep X", Some("env")),
        (Some(&["rm"]), &[], "sudo rm x", None),
        // An `env` wrapper is an unread form, so an allow list refuses it
        // even when `env` is listed.
        (None, &["sudo"], "sudo -s", Some("sudo")),
        (None, &["sudo"], "sudo rm x", Some("sudo")),
        (None, &["env"], "env FOO=1 make", Some("env")),
        (None, &["rm"], "timeout 5s rm -rf /", Some("rm")),
        (None, &["rm"], "sudo --user root rm x", Some("rm")),
        (
            Some(&["echo"]),
            &[],
            "echo 'id' | sudo -sp echo",
            Some("sudo"),
        ),
        (Some(&["echo"]), &[], "timeout 5s echo x", None),
        (
            Some(&["env"]),
            &[],
            "env --split-string 'sh -c id'",
            Some("sh"),
        ),
        (Some(&["env"]), &[], "sudo -s --prom env", Some("sudo")),
        (Some(&["echo"]), &[], "sudo -s echo", Some("sudo")),
        (Some(&["echo"]), &[], "sudo -iu root echo", Some("sudo")),
        (None, &["rm"], "sudo -s rm x", Some("rm")),
        (None, &["rm"], "env -S 'sudo rm x'", Some("rm")),
        (
            Some(&["env", "sudo"]),
            &[],
            "env -S 'sudo rm x'",
            Some("rm"),
        ),
    ];
    // These lines have a `;`, an assignment word or a quote, so `cmd.exe` can
    // read them in another way (SMA-1003).
    let sh_cases: &[Case] = &[
        (Some(&["echo"]), &[], "echo ok; >out.txt", None),
        (Some(&["echo"]), &[], "TZ=UTC echo x", None),
        // An option value of a shell is not a program.
        (
            Some(&["bash", "echo"]),
            &[],
            "bash -o pipefail -c 'echo x'",
            None,
        ),
        (
            Some(&["bash", "echo"]),
            &[],
            "bash -O extglob -c 'echo x'",
            None,
        ),
    ];
    let windows_cases: &[Case] = &[(Some(&["echo"]), &[], "echo ok && >out.txt", None)];
    let sh_cases = if cfg!(windows) {
        windows_cases
    } else {
        sh_cases
    };
    for (allow, deny, line, denied) in cases.iter().chain(sh_cases) {
        let (result, seen) = run_with_lists(*allow, deny, line).await;
        match denied {
            Some(program) => {
                let Err(ToolError::Denied { reason }) = result else {
                    panic!("`{line}` must be denied, got {result:?}");
                };
                assert!(
                    reason.contains(&format!("`{program}`")),
                    "`{line}`: reason `{reason}` must name `{program}`"
                );
                assert!(seen.is_empty(), "`{line}`: the backend must see nothing");
            }
            None => {
                assert!(result.is_ok(), "`{line}` must be permitted, got {result:?}");
                assert_eq!(seen, [line.to_string()], "`{line}`: backend input");
            }
        }
    }
}

#[test]
fn isolation_has_virtualized_variant() {
    // Virtualized is a distinct, stronger tier than OsKernel.
    let g = SandboxGuarantees::new(
        Isolation::Virtualized,
        Isolation::None,
        Isolation::Virtualized,
        "vm",
    );
    assert_eq!(g.filesystem, Isolation::Virtualized);
    assert_eq!(g.syscalls, Isolation::Virtualized);
    assert_ne!(Isolation::Virtualized, Isolation::OsKernel);
}
