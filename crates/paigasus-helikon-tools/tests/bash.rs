#![allow(missing_docs)]

use std::time::Duration;

use paigasus_helikon_core::{RunContext, Tool, ToolContext, ToolEffect, ToolError};
use paigasus_helikon_tools::{BashTool, HostBackend, Sandbox};

fn tool_ctx() -> ToolContext<()> {
    let run_ctx: RunContext<()> = RunContext::ephemeral(());
    run_ctx.to_tool_context()
}

#[cfg(unix)]
#[tokio::test]
async fn bash_runs_in_sandbox_cwd() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("marker.txt"), "x").unwrap();
    let tool: BashTool =
        BashTool::new(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build());
    assert_eq!(tool.name(), "Bash");
    assert_eq!(tool.effect(), ToolEffect::SideEffect);

    let out = tool
        .invoke(&tool_ctx(), serde_json::json!({ "command": "ls" }))
        .await
        .unwrap();
    assert!(out.content["stdout"]
        .as_str()
        .unwrap()
        .contains("marker.txt"));
    assert_eq!(out.content["exit_code"], 0);
    assert_eq!(out.content["timed_out"], false);
}

#[cfg(unix)]
#[tokio::test]
async fn bash_times_out() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool = BashTool::new(
        HostBackend::builder(Sandbox::open(tmp.path()).unwrap())
            .timeout(Duration::from_millis(200))
            .build(),
    );
    let out = tool
        .invoke(&tool_ctx(), serde_json::json!({ "command": "sleep 5" }))
        .await
        .unwrap();
    assert_eq!(out.content["timed_out"], true);
}

#[cfg(unix)]
#[tokio::test]
async fn bash_truncates_output() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool = BashTool::new(
        HostBackend::builder(Sandbox::open(tmp.path()).unwrap())
            .max_output_bytes(16)
            .build(),
    );
    let out = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "printf 'abcdefghijklmnopqrstuvwxyz'" }),
        )
        .await
        .unwrap();
    assert_eq!(out.content["truncated"], true);
    assert!(out.content["stdout"].as_str().unwrap().len() <= 16);
}

#[cfg(unix)]
#[tokio::test]
async fn bash_denies_blocked_command() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .deny_commands(["rm"])
            .build();
    let err = tool
        .invoke(&tool_ctx(), serde_json::json!({ "command": "rm -rf /" }))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }));
}

#[cfg(unix)]
#[tokio::test]
async fn bash_timeout_with_background_process_does_not_hang() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool = BashTool::new(
        HostBackend::builder(Sandbox::open(tmp.path()).unwrap())
            .timeout(Duration::from_millis(300))
            .build(),
    );
    // The foreground `sleep 30` outlives the timeout; the backgrounded one
    // would, before the group-kill fix, hold the stdout pipe open and hang
    // invoke forever. The outer timeout guards against a regression.
    // Worst case with the concurrent drain: tool timeout (0.3s) + GRACE reap
    // (5s) + one GRACE reader drain (5s) ≈ 10.3s. 20s leaves headroom for slow
    // CI / slow SIGKILL delivery without masking a real hang.
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        tool.invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "sleep 30 & sleep 30" }),
        ),
    )
    .await;
    let out = result
        .expect("invoke must return promptly, not hang")
        .unwrap();
    assert_eq!(out.content["timed_out"], true);
}

#[cfg(unix)]
#[tokio::test]
async fn bash_allow_commands_blocks_unlisted() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .allow_commands(["echo"])
            .build();
    let ok = tool
        .invoke(&tool_ctx(), serde_json::json!({ "command": "echo hi" }))
        .await
        .unwrap();
    assert_eq!(ok.content["exit_code"], 0);
    let err = tool
        .invoke(&tool_ctx(), serde_json::json!({ "command": "ls" }))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }));
}

#[cfg(unix)]
#[tokio::test]
async fn bash_allow_list_refuses_a_substitution_without_running_it() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .allow_commands(["echo"])
            .build();
    let err = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo $(touch c)" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }));
    assert!(!tmp.path().join("c").exists(), "the substitution ran");
}

#[cfg(unix)]
#[tokio::test]
async fn bash_allow_list_refuses_a_payload_that_the_outer_shell_expands() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .allow_commands(["bash", "echo"])
            .build();
    // The outer shell puts `$(touch c)` into the payload, and the inner shell
    // runs it.
    let err = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "X='$(touch c)'; bash -c \"echo $X\"" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }));
    assert!(!tmp.path().join("c").exists(), "the payload ran");
}

#[cfg(unix)]
#[tokio::test]
async fn bash_allow_ignores_a_redirect_without_a_program() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .allow_commands(["echo"])
            .build();
    let out = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo ok; >out.txt" }),
        )
        .await
        .unwrap();
    assert_eq!(out.content["exit_code"], 0);
    assert!(tmp.path().join("out.txt").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn bash_allow_reads_the_command_after_an_ampersand_redirect() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .allow_commands(["echo"])
            .build();
    let out = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo x >|out.txt" }),
        )
        .await
        .unwrap();
    assert_eq!(out.content["exit_code"], 0);
    let written = std::fs::read_to_string(tmp.path().join("out.txt")).unwrap();
    assert_eq!(written, "x\n");
    // dash runs `rm y` here, so the allow list must refuse the line.
    let err = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo x &>f rm y" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }));
}

#[cfg(unix)]
#[tokio::test]
async fn an_allow_list_reads_the_command_behind_a_form() {
    let tmp = tempfile::tempdir().unwrap();
    let tool = |allowed: &[&str]| -> BashTool {
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .allow_commands(allowed.iter().copied())
            .build()
    };
    // bash runs `touch` in the first two lines. Only the first line shows the fix of
    // SMA-1022: before it, the list permitted the line. The other lines were denied
    // before it too, and stay denied.
    for line in [">&-touch echo", ">&-touch c", "<&0 echo x"] {
        let err = tool(&["echo"])
            .invoke(&tool_ctx(), serde_json::json!({ "command": line }))
            .await
            .expect_err(line);
        assert!(matches!(err, ToolError::Denied { .. }), "{line:?}");
    }
    for file in ["echo", "c"] {
        assert!(!tmp.path().join(file).exists(), "the hidden command ran");
    }
    // zsh runs `ls` here, but bash and dash run `touch ls`. The list has `ls` and
    // the name that the matcher gives for the descriptor, and not `touch`.
    let line = "<&0 >! touch ls";
    let err = tool(&["0", "ls"])
        .invoke(&tool_ctx(), serde_json::json!({ "command": line }))
        .await
        .expect_err(line);
    assert!(matches!(err, ToolError::Denied { .. }), "{line:?}");
    assert!(!tmp.path().join("ls").exists(), "the hidden command ran");
    // The matcher also reads the descriptor as a program.
    let out = tool(&["0", "echo"])
        .invoke(&tool_ctx(), serde_json::json!({ "command": "<&0 echo x" }))
        .await
        .unwrap();
    assert_eq!(out.content["exit_code"], 0);
}

#[cfg(unix)]
#[tokio::test]
async fn bash_deny_matches_compound_subcommand() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .deny_commands(["rm"])
            .build();
    // compound: rm is the second sub-command — first-token matching missed this.
    let err = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo ok && rm -rf ." }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }));
    // wrapper-stripped: `nice rm` resolves to program `rm`.
    let err = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "nice rm -rf ." }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }));
    // after a keyword: the shell runs `rm` (SMA-1034).
    let err = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "if true; then rm -rf .; fi" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }));
    // benign compound is allowed and runs.
    let ok = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo ok && ls" }),
        )
        .await
        .unwrap();
    assert_eq!(ok.content["exit_code"], 0);
}

/// The shell runs the command of a substitution also in double quotes, so the
/// deny list reads it there (SMA-1035).
#[cfg(unix)]
#[tokio::test]
async fn bash_deny_reads_a_substitution_in_double_quotes() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .deny_commands(["touch"])
            .build();
    let err = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo \"$(touch c)\"" }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }), "{err:?}");
    assert!(!tmp.path().join("c").exists(), "the substitution ran");
}

/// The allow list names the program of the substitution in its reason. The same
/// text in single quotes is permitted, as before (SMA-1035).
#[cfg(unix)]
#[tokio::test]
async fn bash_allow_list_names_the_program_of_a_substitution() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .allow_commands(["echo"])
            .build();
    let err = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo $(touch c)" }),
        )
        .await
        .unwrap_err();
    let ToolError::Denied { reason } = err else {
        panic!("{err:?}");
    };
    assert!(
        reason.contains("command `touch` is not in the allow list"),
        "{reason:?}"
    );
    assert!(!tmp.path().join("c").exists(), "the substitution ran");
    let ok = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo '$(touch c)'" }),
        )
        .await
        .unwrap();
    assert_eq!(ok.content["stdout"], "$(touch c)\n");
    assert!(!tmp.path().join("c").exists(), "the quoted text ran");
}

/// In `echo } then mv x`, the words after `echo` are arguments. The deny list
/// also reads `mv` there, but the allow list must not refuse the line.
#[cfg(unix)]
#[tokio::test]
async fn bash_allow_list_does_not_read_a_command_after_a_closer() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .allow_commands(["echo"])
            .build();
    let ok = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo } then mv x" }),
        )
        .await
        .unwrap();
    assert_eq!(ok.content["stdout"], "} then mv x\n");
    for (command, reason) in [
        ("echo a; ls", "command `ls` is not in the allow list"),
        (
            "if true; then ls; fi",
            "command `if` is not in the allow list",
        ),
        ("echo $(echo a)", "the allow list cannot check"),
    ] {
        let err = tool
            .invoke(&tool_ctx(), serde_json::json!({ "command": command }))
            .await
            .unwrap_err();
        let ToolError::Denied { reason: got } = err else {
            panic!("{command:?} gives {err:?}");
        };
        assert!(got.contains(reason), "{command:?} gives {got:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn bash_allow_requires_all_subcommands() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::builder(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build())
            .allow_commands(["echo", "ls"])
            .build();
    // every sub-command allowed → runs.
    let ok = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo hi && ls" }),
        )
        .await
        .unwrap();
    assert_eq!(ok.content["exit_code"], 0);
    // one disallowed sub-command (rm) → denied (rm never executes).
    let err = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo hi && rm -rf ." }),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Denied { .. }));
}

#[cfg(unix)]
#[tokio::test]
async fn bash_env_is_scrubbed() {
    let tmp = tempfile::tempdir().unwrap();
    // Override the allowlist to PATH only, so HOME (set in the parent env) is
    // scrubbed from the child.
    let tool: BashTool = BashTool::new(
        HostBackend::builder(Sandbox::open(tmp.path()).unwrap())
            .env_allowlist(["PATH"])
            .build(),
    );
    let out = tool
        .invoke(
            &tool_ctx(),
            serde_json::json!({ "command": "echo \"home=[$HOME]\"" }),
        )
        .await
        .unwrap();
    assert_eq!(out.content["stdout"].as_str().unwrap().trim(), "home=[]");
}

#[cfg(unix)]
#[tokio::test]
async fn bash_reports_nonzero_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let tool: BashTool =
        BashTool::new(HostBackend::builder(Sandbox::open(tmp.path()).unwrap()).build());
    let out = tool
        .invoke(&tool_ctx(), serde_json::json!({ "command": "exit 3" }))
        .await
        .unwrap();
    assert_eq!(out.content["exit_code"], 3);
    assert_eq!(out.content["timed_out"], false);
}
