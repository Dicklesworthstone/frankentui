// SPDX-License-Identifier: Apache-2.0
//! Regression tests enforcing `doctor_frankentui` module hygiene and repro
//! command contracts (bd-hv1k5.13).

use std::collections::BTreeSet;

/// Pure `*_tests.rs` modules in `src/lib.rs` must NEVER be exported as non-test
/// `pub mod` APIs. Only the two experimental CLI/gauntlet harness modules
/// (`alien_kernel_tests`, `rollout_gate_tests`) may remain `#[cfg(feature = "experimental")] pub mod`.
#[test]
fn lib_rs_does_not_export_pure_test_modules_or_uncalled_core_modules() {
    let lib_src = include_str!("../src/lib.rs");
    let allowed_experimental_harnesses: BTreeSet<&str> =
        ["alien_kernel_tests", "rollout_gate_tests"]
            .into_iter()
            .collect();
    let forbidden_default_core: BTreeSet<&str> = ["harness", "intent_inference", "migration_ir"]
        .into_iter()
        .collect();

    let mut prev_cfg = "";
    for line in lib_src.lines() {
        let trimmed = line.trim();
        if trimmed == "#[cfg(test)]" {
            break;
        }
        if trimmed == "#[cfg(feature = \"experimental\")]" {
            prev_cfg = "experimental";
            continue;
        }
        if trimmed == "#[cfg(all(test, feature = \"experimental\"))]" {
            prev_cfg = "experimental-test";
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("pub mod ")
            && let Some(mod_name) = rest.strip_suffix(';')
        {
            if mod_name.ends_with("_tests") {
                assert!(
                    allowed_experimental_harnesses.contains(mod_name) && prev_cfg == "experimental",
                    "pure test module `{mod_name}` must be `#[cfg(all(test, feature = \"experimental\"))] mod`, not `pub mod`"
                );
            }
            if forbidden_default_core.contains(mod_name) {
                assert_eq!(
                    prev_cfg, "experimental",
                    "module `{mod_name}` must be gated behind `#[cfg(feature = \"experimental\")]`, not default core"
                );
            }
            prev_cfg = "";
        } else if !trimmed.is_empty() {
            prev_cfg = "";
        }
    }
}

#[cfg(feature = "experimental")]
#[test]
fn flagship_migrations_and_killer_demo_repro_commands_match_current_cli_contracts() {
    use clap::Parser;
    use doctor_frankentui::cli::Cli;
    use doctor_frankentui::flagship_migrations::{
        default_flagship_exemplars, run_flagship_migrations,
    };
    use doctor_frankentui::killer_demo::{KillerDemos, default_demo_specs};

    let exemplars = default_flagship_exemplars();
    for ex in &exemplars {
        assert!(
            !ex.generated_project.contains("Flex::row("),
            "exemplar `{}` cites non-existent Flex::row()",
            ex.exemplar_id
        );
        assert!(
            !ex.demo_manifest.demo_command.contains("FTUI_HARNESS_VIEW"),
            "exemplar `{}` demo_command uses retracted FTUI_HARNESS_VIEW: {}",
            ex.exemplar_id,
            ex.demo_manifest.demo_command
        );
        for cmd in &ex.repro_commands {
            assert!(
                !cmd.contains("FTUI_HARNESS_VIEW"),
                "exemplar `{}` repro command uses retracted FTUI_HARNESS_VIEW: {cmd}",
                ex.exemplar_id
            );
            verify_command_contract(cmd);
        }
        verify_command_contract(&ex.demo_manifest.demo_command);
    }

    let flagship_report = run_flagship_migrations("hygiene-check", &exemplars);
    for row in &flagship_report.records {
        verify_command_contract(&row.reproduction_command);
    }
    verify_command_contract(&flagship_report.replay_command);
    verify_command_contract(&flagship_report.summary.replay_command);

    let tmp = tempfile::tempdir().expect("tempdir for killer-demo hygiene check");
    let specs = default_demo_specs();
    let kd_report = KillerDemos::new("hygiene-check")
        .run(tmp.path(), &specs)
        .expect("run killer-demo specs");
    for exec in &kd_report.executions {
        for cmd in &exec.contract.commands {
            verify_command_contract(cmd);
        }
        verify_command_contract(&exec.ledger_entry.reproduction_command);
    }
    verify_command_contract(&kd_report.summary.replay_command);

    fn verify_command_contract(raw_cmd: &str) {
        let cmd = raw_cmd.split(" #").next().unwrap_or(raw_cmd).trim();
        assert!(
            !cmd.contains("FTUI_HARNESS_VIEW"),
            "retracted FTUI_HARNESS_VIEW found in: {cmd}"
        );
        if cmd.starts_with("cargo run -p doctor_frankentui ") {
            let parts: Vec<&str> = cmd.split_whitespace().collect();
            let sep = parts
                .iter()
                .position(|p| *p == "--")
                .unwrap_or_else(|| panic!("missing `--` separator in: {cmd}"));
            let subcmd = parts[sep + 1];
            let experimental_subcmds = ["flagship-migrations", "killer-demo"];
            if experimental_subcmds.contains(&subcmd) {
                assert!(
                    cmd.contains("--features experimental"),
                    "experimental doctor_frankentui command missing `--features experimental`: {cmd}"
                );
            }
            let mut argv = vec!["doctor_frankentui"];
            for tok in &parts[sep + 1..] {
                argv.push(tok.trim_matches('\''));
            }
            Cli::try_parse_from(&argv)
                .unwrap_or_else(|err| panic!("doctor_frankentui CLI rejected `{cmd}`: {err}"));
        } else if cmd.starts_with("cargo test -p doctor_frankentui ") {
            assert!(
                cmd.contains("--features experimental"),
                "experimental doctor_frankentui test command missing `--features experimental`: {cmd}"
            );
        } else if cmd.starts_with("cargo run -p ftui-demo-showcase ") {
            assert!(
                cmd.contains("-- --screen="),
                "showcase command should select screen via `-- --screen=N`: {cmd}"
            );
        }
    }
}
