#!/bin/bash
set -euo pipefail

# FrankenOS UCR-11 (bd-fos-ucr-11-9rj / frankenos/fos-fyo2k):
# Reproducible exported-boundary qualification script verifying BackendPresenter
# coverage across every supported Program host on this target, with independent
# expected-result oracles, host-output escape detection, presenter failure
# propagation, and explicit failing controls.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LIB_DIR="$SCRIPT_DIR/../lib"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"

# shellcheck source=/dev/null
source "$LIB_DIR/common.sh"
# shellcheck source=/dev/null
source "$LIB_DIR/logging.sh"

E2E_PYTHON="${E2E_PYTHON:-python3}"
export E2E_LOG_DIR="${E2E_LOG_DIR:-/tmp/ftui_ucr11_presenter_host_$(date -u +%Y%m%dT%H%M%SZ)_$$}"
export E2E_RESULTS_DIR="${E2E_RESULTS_DIR:-$E2E_LOG_DIR/results}"
export LOG_FILE="${LOG_FILE:-$E2E_LOG_DIR/presenter_host_coverage.log}"
REPORT_JSON="${UCR11_REPORT_JSON:-$E2E_LOG_DIR/ucr11_presenter_host_qualification.json}"
mkdir -p "$E2E_LOG_DIR" "$E2E_RESULTS_DIR" "$(dirname "$REPORT_JSON")"

export CARGO_BUILD_FINGERPRINT=content

run_cargo() {
    if [[ -n "${UCR11_CARGO_RUNNER:-}" ]]; then
        # Split runner prefix (e.g. "rch exec --worker hz4 --") intentionally.
        # shellcheck disable=SC2206
        local runner=($UCR11_CARGO_RUNNER)
        "${runner[@]}" cargo -Zchecksum-freshness "$@"
    else
        cargo -Zchecksum-freshness "$@"
    fi
}

FIXTURE_NATIVE="crates/ftui/tests/presenter_host_coverage.rs"
FIXTURE_WEB="crates/ftui-web/tests/presenter_host_coverage.rs"

cd "$PROJECT_ROOT"
FIXTURE_DIGEST="sha256:$(cat "$FIXTURE_NATIVE" "$FIXTURE_WEB" | sha256sum | awk '{print $1}')"
GIT_REV="$(git rev-parse HEAD 2>/dev/null || echo unknown)"
GIT_DIRTY="false"
if [[ -n "$(git status --porcelain 2>/dev/null || true)" ]]; then
    GIT_DIRTY="true"
fi
HOST_TARGET="$(rustc -vV 2>/dev/null | awk '/^host:/ {print $2}')"
HOST_TARGET="${HOST_TARGET:-unknown}"

BACKEND_LOG="$E2E_LOG_DIR/ftui_backend_presenter.log"
NATIVE_LOG="$E2E_LOG_DIR/ftui_presenter_host_coverage.log"
WEB_LOG="$E2E_LOG_DIR/ftui_web_presenter_host_coverage.log"

log_info "UCR-11 presenter host qualification (rev=${GIT_REV:0:12}, target=${HOST_TARGET})"
log_info "Fixture digest: $FIXTURE_DIGEST"

run_step() {
    local case_name="$1"
    local log_path="$2"
    shift 2
    local start_ms end_ms duration_ms rc=0
    start_ms="$(e2e_monotonic_ms)" || start_ms=0
    if run_cargo "$@" >"$log_path" 2>&1; then
        rc=0
    else
        rc=$?
    fi
    end_ms="$(e2e_monotonic_ms)" || end_ms="$start_ms"
    duration_ms=$((end_ms - start_ms))
    if (( rc == 0 )); then
        log_test_pass "$case_name"
        record_result "$case_name" "passed" "$duration_ms" "$log_path"
    else
        log_test_fail "$case_name" "exit=$rc (see $log_path)"
        record_result "$case_name" "failed" "$duration_ms" "$log_path" "cargo test failed with exit $rc"
    fi
    return "$rc"
}

BACKEND_RC=0
NATIVE_RC=0
WEB_RC=0

run_step "ucr11_ftui_backend_presenter_contract" "$BACKEND_LOG" \
    test -p ftui-backend --lib -- presenter || BACKEND_RC=$?

run_step "ucr11_ftui_native_and_pty_hosts" "$NATIVE_LOG" \
    test -p ftui --features default,render-thread --test presenter_host_coverage -- --nocapture || NATIVE_RC=$?

run_step "ucr11_ftui_web_step_program_host" "$WEB_LOG" \
    test -p ftui-web --test presenter_host_coverage -- --nocapture || WEB_RC=$?

"$E2E_PYTHON" - "$REPORT_JSON" "$GIT_REV" "$GIT_DIRTY" "$HOST_TARGET" "$FIXTURE_DIGEST" \
    "$BACKEND_RC" "$BACKEND_LOG" "$NATIVE_RC" "$NATIVE_LOG" "$WEB_RC" "$WEB_LOG" <<'PY'
import json
import os
import re
import sys

(
    report_path,
    git_rev,
    git_dirty,
    host_target,
    fixture_digest,
    backend_rc,
    backend_log,
    native_rc,
    native_log,
    web_rc,
    web_log,
) = sys.argv[1:]

backend_rc = int(backend_rc)
native_rc = int(native_rc)
web_rc = int(web_rc)

TEST_LINE_RE = re.compile(r"^test\s+([A-Za-z0-9_:]+)\s+\.\.\.\s+(ok|FAILED|ignored)\s*$")
SENSITIVE_PATH_RE = re.compile(r"/(?:home|Users)/[^/\s\"']+")

def redact(text: str) -> str:
    return SENSITIVE_PATH_RE.sub("/<redacted-home>", text)

def parse_cargo_log(path: str):
    passed, failed, ignored = [], [], []
    first_failure_line = None
    if os.path.exists(path):
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            lines = f.read().splitlines()
        for line in lines:
            m = TEST_LINE_RE.match(line.strip())
            if m:
                name, status = m.group(1), m.group(2)
                if status == "ok":
                    passed.append(name)
                elif status == "FAILED":
                    failed.append(name)
                    if first_failure_line is None:
                        first_failure_line = redact(line.strip())
                elif status == "ignored":
                    ignored.append(name)
        if first_failure_line is None:
            for line in lines:
                if "panicked at" in line or "error[" in line:
                    first_failure_line = redact(line.strip())
                    break
    return passed, failed, ignored, first_failure_line

b_pass, b_fail, b_ign, b_err = parse_cargo_log(backend_log)
n_pass, n_fail, n_ign, n_err = parse_cargo_log(native_log)
w_pass, w_fail, w_ign, w_err = parse_cargo_log(web_log)

def cell_status(rc: int, test_name: str, passed_list, failed_list):
    if test_name in passed_list and rc == 0:
        return "passed"
    if test_name in failed_list or rc != 0:
        return "failed"
    return "unrun"

is_unix = ("linux" in host_target) or ("darwin" in host_target) or ("bsd" in host_target)
is_windows = "windows" in host_target

cells = [
    {
        "cell": "ftui-backend-presenter-contract",
        "crate": "ftui-backend",
        "features": "default",
        "status": "passed" if (backend_rc == 0 and len(b_pass) > 0 and not b_fail) else "failed",
        "expected": "BackendPresenter default sanitization (Strip/SgrOnly/Raw) and defaults pass",
        "observed_tests": {"passed": b_pass, "failed": b_fail},
        "first_divergence": b_err if backend_rc != 0 else None,
    },
    {
        "cell": "headless-program-host",
        "crate": "ftui",
        "features": "default,render-thread",
        "status": cell_status(native_rc, "headless_host_presenter_coverage_and_fault_propagation", n_pass, n_fail),
        "expected": "Setup resize/screen_mode, oracle-identical AltScreen+Inline frames, sanitized logs, OSC52, teardown, and Present/Log/Osc52/Flush/BeginShutdown fault propagation",
        "observed_tests": {
            "passed": [t for t in n_pass if t == "headless_host_presenter_coverage_and_fault_propagation"],
            "failed": [t for t in n_fail if t == "headless_host_presenter_coverage_and_fault_propagation"],
        },
        "first_divergence": n_err if cell_status(native_rc, "headless_host_presenter_coverage_and_fault_propagation", n_pass, n_fail) == "failed" else None,
    },
    {
        "cell": "render-thread-program-host",
        "crate": "ftui",
        "features": "default,render-thread",
        "status": cell_status(native_rc, "render_thread_host_presenter_coverage_and_fault_propagation", n_pass, n_fail),
        "expected": "Mode B RenderThreadPresenter VT-decoded frames match independent oracle, OSC52 emitted, and background write failure propagates through Program::run()",
        "observed_tests": {
            "passed": [t for t in n_pass if t == "render_thread_host_presenter_coverage_and_fault_propagation"],
            "failed": [t for t in n_fail if t == "render_thread_host_presenter_coverage_and_fault_propagation"],
        },
        "first_divergence": n_err if cell_status(native_rc, "render_thread_host_presenter_coverage_and_fault_propagation", n_pass, n_fail) == "failed" else None,
    },
    {
        "cell": "native-tty-unix-pty-host",
        "crate": "ftui",
        "features": "default,render-thread",
        "status": (
            cell_status(native_rc, "unix_pty_hosts::native_tty_pty_host_presenter_coverage_escape_detector_and_failing_control", n_pass, n_fail)
            if is_unix
            else "unrun"
        ),
        "expected": "Live PTY Program::with_native_backend_presenter & open_with_presenter match oracle across resize, zero escaped fixture bytes in PTY, Present/BeginShutdown faults propagate, and leak control caught",
        "observed_tests": {
            "passed": [t for t in n_pass if "native_tty_pty_host" in t],
            "failed": [t for t in n_fail if "native_tty_pty_host" in t],
        },
        "reason": None if is_unix else "requires Unix target for ftui-tty native PTY host",
        "first_divergence": n_err if is_unix and cell_status(native_rc, "unix_pty_hosts::native_tty_pty_host_presenter_coverage_escape_detector_and_failing_control", n_pass, n_fail) == "failed" else None,
    },
    {
        "cell": "crossterm-unix-pty-host",
        "crate": "ftui",
        "features": "default,render-thread",
        "status": (
            cell_status(native_rc, "unix_pty_hosts::crossterm_pty_host_presenter_coverage_escape_detector_and_failing_control", n_pass, n_fail)
            if is_unix
            else "unrun"
        ),
        "expected": "Live PTY Program::with_config_presenter matches oracle across resize, zero escaped fixture bytes in PTY, Present/BeginShutdown faults propagate, and leak control caught",
        "observed_tests": {
            "passed": [t for t in n_pass if "crossterm_pty_host" in t],
            "failed": [t for t in n_fail if "crossterm_pty_host" in t],
        },
        "reason": None if is_unix else "requires Unix PTY harness for crossterm Unix cell",
        "first_divergence": n_err if is_unix and cell_status(native_rc, "unix_pty_hosts::crossterm_pty_host_presenter_coverage_escape_detector_and_failing_control", n_pass, n_fail) == "failed" else None,
    },
    {
        "cell": "web-step-program-host",
        "crate": "ftui-web",
        "features": "default",
        "status": "passed" if (web_rc == 0 and len(w_pass) >= 4 and not w_fail) else "failed",
        "expected": "StepProgram::with_presenter & StepProgram::new match oracle across resize, sanitize logs, route geometry markers, call flush+begin_shutdown, and propagate Present/Log/Flush/BeginShutdown faults",
        "observed_tests": {"passed": w_pass, "failed": w_fail},
        "first_divergence": w_err if web_rc != 0 else None,
    },
    {
        "cell": "failing-controls",
        "crate": "ftui+ftui-web",
        "features": "default,render-thread",
        "status": (
            "passed"
            if (
                native_rc == 0
                and web_rc == 0
                and "failing_controls_detect_cell_divergence_and_host_escape" in n_pass
                and "web_failing_control_detects_single_cell_divergence" in w_pass
            )
            else "failed"
        ),
        "expected": "Injected 1-cell mutation and injected stdout fixture leak both fail loudly with exact first divergence coordinates/byte offset",
        "observed_tests": {
            "passed": [t for t in n_pass + w_pass if "failing_control" in t],
            "failed": [t for t in n_fail + w_fail if "failing_control" in t],
        },
        "first_divergence": (n_err or w_err) if (native_rc != 0 or web_rc != 0) else None,
    },
    {
        "cell": "windows-crossterm-live-console",
        "crate": "ftui",
        "features": "default",
        "status": "unrun" if not is_windows else "unrun",
        "expected": "Live Windows ConPTY execution of Program::open_with_presenter / with_config_presenter",
        "observed_tests": {"passed": [], "failed": []},
        "reason": "no native Windows ConPTY execution host in this runner (compile-only verification available via x86_64-pc-windows-gnu cross-check)",
        "first_divergence": None,
    },
    {
        "cell": "wasm32-browser-step-program",
        "crate": "ftui-web",
        "features": "default",
        "status": "unrun",
        "expected": "wasm32-unknown-unknown browser execution of StepProgram::with_presenter",
        "observed_tests": {"passed": [], "failed": []},
        "reason": "StepProgram::with_presenter verified on native host target; live wasm32-unknown-unknown browser run not executed in this script",
        "first_divergence": None,
    },
]

passed_cells = sum(1 for c in cells if c["status"] == "passed")
failed_cells = sum(1 for c in cells if c["status"] == "failed")
unrun_cells = sum(1 for c in cells if c["status"] == "unrun")

first_div = next((c["first_divergence"] for c in cells if c["first_divergence"]), None)
if first_div is None and failed_cells > 0:
    first_div = f"failed cells: {[c['cell'] for c in cells if c['status'] == 'failed']}"

report = {
    "contract": "FrankenOS UCR-11 (UIX.03 G2 / fos-alcni)",
    "upstream_bead": "bd-fos-ucr-11-9rj",
    "downstream_ref": "frankenos/fos-fyo2k",
    "revision": git_rev,
    "worktree_dirty": git_dirty == "true",
    "target": host_target,
    "features": {
        "ftui-backend": "default",
        "ftui": "default,render-thread",
        "ftui-web": "default",
    },
    "fixtures": [
        "crates/ftui/tests/presenter_host_coverage.rs",
        "crates/ftui-web/tests/presenter_host_coverage.rs",
    ],
    "fixture_digest": fixture_digest,
    "redaction_policy": "repo_relative_paths_only; home_paths_redacted; no_env_values_or_hostnames_recorded",
    "case_counts": {
        "matrix_cells": {
            "passed": passed_cells,
            "failed": failed_cells,
            "unrun": unrun_cells,
        },
        "unit_and_integration_tests": {
            "passed": len(b_pass) + len(n_pass) + len(w_pass),
            "failed": len(b_fail) + len(n_fail) + len(w_fail),
            "ignored_pty_child_entry": len(b_ign) + len(n_ign) + len(w_ign),
        },
    },
    "expected": "All runnable host cells pass oracle frame comparison, host-output escape detection, presenter fault propagation, and failing controls; non-host cells reported honestly as unrun",
    "observed": {
        "overall": "pass_with_unrun_cross_host_cells" if failed_cells == 0 else "fail",
        "cells": cells,
    },
    "first_divergence": first_div,
    "replay_command": "bash tests/e2e/scripts/test_presenter_host_coverage.sh",
}

with open(report_path, "w", encoding="utf-8") as f:
    json.dump(report, f, indent=2)
    f.write("\n")

print(json.dumps({
    "report": redact(report_path),
    "revision": git_rev[:12],
    "target": host_target,
    "fixture_digest": fixture_digest,
    "case_counts": report["case_counts"],
    "first_divergence": first_div,
}, indent=2))
PY

if (( BACKEND_RC != 0 || NATIVE_RC != 0 || WEB_RC != 0 )); then
    log_error "UCR-11 presenter host qualification FAILED (backend=$BACKEND_RC native=$NATIVE_RC web=$WEB_RC); report=$REPORT_JSON"
    exit 1
fi

log_info "UCR-11 presenter host qualification PASSED on runnable cells; report=$REPORT_JSON"
exit 0
