//! Static hints for the authenticated loopback dashboard only. The tool
//! registry advertises schemas, not whether a particular call will work.
//! Never resolve a path, inspect a recipe, query a process or call a tool here.
use super::{Core, Spec, TOOLS, V, json, schema};

struct Conditions<'a> {
    windows: bool,
    kompas_built: bool,
    mode: &'a str,
    has_reference_workspaces: bool,
    allow_programs_with_references: bool,
    kompas_live: bool,
    allow_screen_capture: bool,
}

impl Conditions<'_> {
    fn classify(
        &self,
        spec: &Spec,
        disabled_in_settings: bool,
    ) -> (&'static str, Vec<&'static str>) {
        let (name, _, _, read_only) = *spec;
        let kompas = name.starts_with("kompas_");
        let capture = name == "take_screenshot";
        let live_cad = matches!(
            name,
            "kompas_document_info" | "kompas_export" | "kompas_edit_copy"
        );
        let safe = self.mode == "safe";
        let mut reasons = Vec::new();

        if disabled_in_settings {
            reasons.push("disabled_in_settings");
        }
        if kompas && !self.kompas_built {
            reasons.push("kompas_not_built");
        }
        // The compiled status tool also returns a platform record on Linux.
        let requires_windows = capture || kompas && self.kompas_built && name != "kompas_status";
        if !self.windows && requires_windows {
            reasons.push("windows_required");
        }
        if !reasons.is_empty() {
            return ("disabled", reasons);
        }

        // A branch list is read-only. Other branch actions are checked separately
        // by Core::call and os::git; do not describe the whole tool as blocked.
        if safe && (!read_only || live_cad) && name != "git_branch" {
            reasons.push("safe_read_only");
        }
        if capture && self.mode != "agent" {
            reasons.push("capture_requires_agent");
        }
        if capture && !self.allow_screen_capture {
            reasons.push("capture_opt_in_required");
        }
        if live_cad && !self.kompas_live {
            reasons.push("kompas_live_disabled");
        }
        if self.has_reference_workspaces
            && !self.allow_programs_with_references
            && matches!(name, "run_command" | "start_process")
        {
            reasons.push("programs_blocked_with_references");
        }
        if !reasons.is_empty() {
            return ("disabled", reasons);
        }
        if safe && name == "git_branch" {
            reasons.push("branch_list_only");
        } else if self.has_reference_workspaces && writes_in_workspace(name) {
            reasons.push("readonly_workspace_scope");
        }
        // On non-Windows this returns a receipt, but does not show a notification.
        if name == "notify" && !self.windows {
            reasons.push("desktop_notification_unavailable");
        }
        (
            if reasons.is_empty() {
                "available"
            } else {
                "limited"
            },
            reasons,
        )
    }
}

// These tool families apply target/reference path checks at call time. Only
// say that configured references may limit operations; no target is inspected.
fn writes_in_workspace(name: &str) -> bool {
    matches!(
        name,
        "write_file"
            | "edit_file"
            | "edit_lines"
            | "apply_patch"
            | "create_directory"
            | "copy_path"
            | "move_path"
            | "delete_path"
            | "undo_change"
            | "git_add"
            | "git_commit"
            | "git_restore"
            | "git_branch"
            | "replace_symbol"
            | "latex_build"
            | "kompas_export"
            | "kompas_edit_copy"
    )
}

pub(super) fn catalog(core: &Core) -> Vec<V> {
    let inputs = Conditions {
        windows: cfg!(windows),
        kompas_built: cfg!(feature = "kompas"),
        mode: &core.app.mode,
        has_reference_workspaces: !core.app.ro.is_empty(),
        allow_programs_with_references: core.app.cfg["allow_programs_with_readonly_workspaces"]
            == true,
        kompas_live: core.app.cfg["kompas_live"] == true,
        allow_screen_capture: core.app.cfg["allow_screen_capture"] == true,
    };
    TOOLS
        .iter()
        .map(|spec| {
            let (state, reason_codes) = inputs.classify(spec, core.disabled_in_settings(spec.0));
            let mut row = if state == "disabled" {
                // A disabled name and reason is enough. Never expose its arguments.
                json!({"name":spec.0})
            } else {
                schema(spec)
            };
            row["dashboard_availability"] = json!({"state":state,"reason_codes":reason_codes});
            row
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn windows(mode: &str) -> Conditions<'_> {
        Conditions {
            windows: true,
            kompas_built: true,
            mode,
            has_reference_workspaces: false,
            allow_programs_with_references: false,
            kompas_live: false,
            allow_screen_capture: false,
        }
    }

    fn assert_state(
        ctx: &Conditions<'_>,
        tool: &str,
        disabled: bool,
        state: &str,
        reasons: &[&str],
    ) {
        let spec = TOOLS.iter().find(|spec| spec.0 == tool).unwrap();
        assert_eq!(
            ctx.classify(spec, disabled),
            (state, reasons.to_vec()),
            "{tool}"
        );
    }

    #[test]
    fn safe_mode_preserves_branch_list_and_plain_reading() {
        let ctx = windows("safe");
        assert_state(&ctx, "git_branch", false, "limited", &["branch_list_only"]);
        assert_state(&ctx, "read_file", false, "available", &[]);
        for name in [
            "write_file",
            "edit_file",
            "apply_patch",
            "save_checkpoint",
            "record_check",
            "git_commit",
            "stop_process",
            "latex_build",
        ] {
            assert_state(&ctx, name, false, "disabled", &["safe_read_only"]);
        }
        assert_state(&ctx, "kompas_status", false, "available", &[]);
        assert_state(&ctx, "kompas_api_search", false, "available", &[]);
        assert_state(
            &ctx,
            "take_screenshot",
            false,
            "disabled",
            &[
                "safe_read_only",
                "capture_requires_agent",
                "capture_opt_in_required",
            ],
        );
        assert_state(
            &ctx,
            "kompas_document_info",
            false,
            "disabled",
            &["safe_read_only", "kompas_live_disabled"],
        );
        assert_state(
            &ctx,
            "read_file",
            true,
            "disabled",
            &["disabled_in_settings"],
        );
        assert_state(
            &ctx,
            "git_branch",
            true,
            "disabled",
            &["disabled_in_settings"],
        );
    }

    #[test]
    fn build_platform_and_local_prerequisites_are_independent() {
        let mut ctx = windows("developer");
        assert_state(
            &ctx,
            "take_screenshot",
            false,
            "disabled",
            &["capture_requires_agent", "capture_opt_in_required"],
        );
        assert_state(
            &ctx,
            "kompas_document_info",
            false,
            "disabled",
            &["kompas_live_disabled"],
        );
        ctx.allow_screen_capture = true;
        ctx.kompas_live = true;
        assert_state(&ctx, "kompas_document_info", false, "available", &[]);
        assert_state(
            &ctx,
            "take_screenshot",
            false,
            "disabled",
            &["capture_requires_agent"],
        );
        ctx.mode = "agent";
        assert_state(&ctx, "take_screenshot", false, "available", &[]);
        ctx.windows = false;
        assert_state(&ctx, "kompas_status", false, "available", &[]);
        assert_state(
            &ctx,
            "kompas_api_search",
            false,
            "disabled",
            &["windows_required"],
        );
        assert_state(
            &ctx,
            "take_screenshot",
            false,
            "disabled",
            &["windows_required"],
        );
        assert_state(
            &ctx,
            "notify",
            false,
            "limited",
            &["desktop_notification_unavailable"],
        );
        assert_state(
            &ctx,
            "kompas_export",
            true,
            "disabled",
            &["disabled_in_settings", "windows_required"],
        );
        ctx.kompas_built = false;
        assert_state(
            &ctx,
            "kompas_status",
            false,
            "disabled",
            &["kompas_not_built"],
        );
        assert_state(
            &ctx,
            "kompas_export",
            true,
            "disabled",
            &["disabled_in_settings", "kompas_not_built"],
        );
    }

    #[test]
    fn references_limit_only_relevant_operations() {
        let mut ctx = windows("developer");
        ctx.has_reference_workspaces = true;
        assert_state(&ctx, "read_file", false, "available", &[]);
        assert_state(
            &ctx,
            "write_file",
            false,
            "limited",
            &["readonly_workspace_scope"],
        );
        assert_state(
            &ctx,
            "git_branch",
            false,
            "limited",
            &["readonly_workspace_scope"],
        );
        assert_state(&ctx, "resume_work", false, "available", &[]);
        assert_state(&ctx, "save_checkpoint", false, "available", &[]);
        assert_state(
            &ctx,
            "run_command",
            false,
            "disabled",
            &["programs_blocked_with_references"],
        );
        assert_state(
            &ctx,
            "start_process",
            false,
            "disabled",
            &["programs_blocked_with_references"],
        );
        assert_state(&ctx, "read_process_output", false, "available", &[]);
        ctx.allow_programs_with_references = true;
        assert_state(&ctx, "run_command", false, "available", &[]);
        assert_state(&ctx, "start_process", false, "available", &[]);
        ctx.mode = "safe";
        assert_state(&ctx, "git_branch", false, "limited", &["branch_list_only"]);
        assert_state(&ctx, "write_file", false, "disabled", &["safe_read_only"]);
    }

    #[test]
    fn local_catalog_does_not_change_mcp_discovery_or_include_private_configuration() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("private-path-195");
        let references = temp.path().join("private-ref-671");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(&references).unwrap();
        let p = temp.path().join("bridge.json");
        let cfg = json!({
            "mode":"safe",
            "workspaces":{"private-main-941":folder,"private-reference-451":references},
            "readonly_workspaces":["private-reference-451"],
            "disabled_tools":["git_diff","private-config-value-231"],
            "token":"private-secret-token-267-512",
            "recipes":{"private-recipe-711":{"program":"private-program-011"}},
            "tunnel_mode":"none"
        });
        fs::write(&p, cfg.to_string()).unwrap();
        let c = Core::new(super::super::settings(&p).unwrap()).unwrap();
        let mcp = c.list();
        let local = catalog(&c);
        let text = serde_json::to_string(&local).unwrap();
        for sentinel in [
            "private-path-195",
            "private-ref-671",
            "private-main-941",
            "private-reference-451",
            "private-config-value-231",
            "private-secret-token-267-512",
            "private-recipe-711",
            "private-program-011",
        ] {
            assert!(!text.contains(sentinel), "{sentinel}");
        }
        assert_eq!(local.len(), TOOLS.len());
        assert_eq!(c.status()["tools"], mcp.len());
        assert!(
            mcp.iter()
                .all(|row| row.get("dashboard_availability").is_none())
        );
        assert!(!mcp.iter().any(|row| row["name"] == "git_diff"));
        let row = |name| local.iter().find(|row| row["name"] == name).unwrap();
        assert_eq!(
            row("git_diff"),
            &json!({
                "name":"git_diff",
                "dashboard_availability":{"state":"disabled","reason_codes":["disabled_in_settings"]}
            })
        );
        assert_eq!(
            row("git_branch")["dashboard_availability"]["state"],
            "limited"
        );
        assert_eq!(
            row("write_file")["dashboard_availability"]["state"],
            "disabled"
        );
        assert!(row("write_file").get("inputSchema").is_none());
        assert!(
            mcp.iter()
                .any(|r| r["name"] == "write_file" && r["inputSchema"].is_object())
        );
        assert!(row("read_file")["inputSchema"].is_object());
        assert_eq!(fs::read_to_string(p).unwrap(), cfg.to_string());
    }
}
