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

# Capture caller-provided log paths BEFORE sourcing logging.sh (which sets
# shared /tmp/ftui_e2e_logs defaults when unset).
PRESET_E2E_LOG_DIR="${E2E_LOG_DIR:-}"
PRESET_E2E_RESULTS_DIR="${E2E_RESULTS_DIR:-}"
PRESET_LOG_FILE="${LOG_FILE:-}"
PRESET_E2E_JSONL_FILE="${E2E_JSONL_FILE:-}"

# shellcheck source=/dev/null
source "$LIB_DIR/common.sh"
# shellcheck source=/dev/null
source "$LIB_DIR/logging.sh"

E2E_PYTHON="${E2E_PYTHON:-python3}"
if [[ -n "$PRESET_E2E_LOG_DIR" ]]; then
    E2E_LOG_DIR="$PRESET_E2E_LOG_DIR"
else
    E2E_LOG_DIR="/tmp/ftui_ucr11_presenter_host_$(date -u +%Y%m%dT%H%M%SZ)_$$"
fi
E2E_RESULTS_DIR="${PRESET_E2E_RESULTS_DIR:-$E2E_LOG_DIR/results}"
LOG_FILE="${PRESET_LOG_FILE:-$E2E_LOG_DIR/presenter_host_coverage.log}"
E2E_JSONL_FILE="${PRESET_E2E_JSONL_FILE:-$E2E_LOG_DIR/e2e.jsonl}"
REPORT_JSON="${UCR11_REPORT_JSON:-$E2E_LOG_DIR/ucr11_presenter_host_qualification.json}"
export E2E_LOG_DIR E2E_RESULTS_DIR LOG_FILE E2E_JSONL_FILE
mkdir -p "$E2E_LOG_DIR" "$E2E_RESULTS_DIR" "$(dirname "$REPORT_JSON")"

export CARGO_BUILD_FINGERPRINT=content

run_cargo() {
    if [[ -n "${UCR11_CARGO_RUNNER:-}" ]]; then
        local -a runner=()
        IFS=' ' read -r -a runner <<< "$UCR11_CARGO_RUNNER"
        if (( ${#runner[@]} > 0 )); then
            e2e_cargo_test_env_guard "${runner[@]}" cargo -Zchecksum-freshness "$@"
            return
        fi
    fi
    e2e_cargo_test_env_guard cargo -Zchecksum-freshness "$@"
}

FIXTURE_NATIVE="crates/ftui/tests/presenter_host_coverage.rs"
FIXTURE_WEB="crates/ftui-web/tests/presenter_host_coverage.rs"

cd "$PROJECT_ROOT"
FIXTURE_DIGEST="$("$E2E_PYTHON" - "$FIXTURE_NATIVE" "$FIXTURE_WEB" <<'PY'
import hashlib, sys
h = hashlib.sha256()
for path in sys.argv[1:]:
    with open(path, "rb") as f:
        data = f.read()
    h.update(path.encode("utf-8"))
    h.update(b"\0")
    h.update(str(len(data)).encode("ascii"))
    h.update(b"\0")
    h.update(data)
print(f"sha256:{h.hexdigest()}")
PY
)"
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
    log_test_start "$case_name"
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
        log_test_fail "$case_name" "exit=$rc (see $(basename "$log_path"))"
        record_result "$case_name" "failed" "$duration_ms" "$log_path" "cargo test failed with exit $rc"
    fi
    return "$rc"
}

BACKEND_RC=0
NATIVE_RC=0
WEB_RC=0

run_step "ucr11_ftui_backend_presenter_contract" "$BACKEND_LOG" \
    test -p ftui-backend --lib -- presenter --test-threads=1 || BACKEND_RC=$?

run_step "ucr11_ftui_native_and_pty_hosts" "$NATIVE_LOG" \
    test -p ftui --features default,render-thread --test presenter_host_coverage -- --test-threads=1 || NATIVE_RC=$?

run_step "ucr11_ftui_web_step_program_host" "$WEB_LOG" \
    test -p ftui-web --test presenter_host_coverage -- --test-threads=1 || WEB_RC=$?

REPORT_RC=0
"$E2E_PYTHON" - "$REPORT_JSON" "$PROJECT_ROOT" "$GIT_REV" "$GIT_DIRTY" "$HOST_TARGET" "$FIXTURE_DIGEST" \
    "$BACKEND_RC" "$BACKEND_LOG" "$NATIVE_RC" "$NATIVE_LOG" "$WEB_RC" "$WEB_LOG" <<'PY' || REPORT_RC=$?
import json
import os
import re
import sys

(
    report_path,
    project_root,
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

TEST_LINE_RE = re.compile(
    r"^test\s+([A-Za-z0-9_:]+)\s+\.\.\.\s+(ok|FAILED|ignored)(?:,.*)?\s*$"
)
FAILURE_HEADER_RE = re.compile(r"^----\s+([A-Za-z0-9_:]+)\s+stdout\s+----$")
SENSITIVE_PATTERNS = [
    (re.compile(re.escape(project_root)), "<repo>"),
    (re.compile(r"/(?:home|Users)/[^/\s\"']+"), "/<redacted-home>"),
    (re.compile(r"/root(?=/|\s|\"|'|$)"), "/<redacted-root>"),
    (re.compile(r"[A-Za-z]:[/\\]Users[/\\][^/\\\s\"']+"), "<redacted-win-home>"),
    (re.compile(r"(?i)(Bearer\s+)[A-Za-z0-9._~+/=-]+"), r"\1<redacted-token>"),
    (re.compile(r"(?i)((?:TOKEN|SECRET|PASSWORD|API_KEY)\s*=\s*)[^\s\"']+"), r"\1<redacted>"),
    (re.compile(r"(https?://)[^/\s@]+:[^/\s@]+@"), r"\1<redacted-creds>@"),
]

def redact(text: str) -> str:
    out = text
    for pat, repl in SENSITIVE_PATTERNS:
        out = pat.sub(repl, out)
    return out

def parse_cargo_log(path: str):
    passed, failed, ignored = [], [], []
    per_test_failure = {}
    global_error = None
    if os.path.exists(path):
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            lines = f.read().splitlines()
        current_failed_test = None
        current_block_lines = []
        in_failures_summary = False

        def flush_block():
            nonlocal current_failed_test, current_block_lines
            if current_failed_test is not None and current_block_lines:
                snippet = None
                for idx, bl in enumerate(current_block_lines):
                    if "panicked at" in bl:
                        nxt = current_block_lines[idx + 1] if idx + 1 < len(current_block_lines) else ""
                        snippet = f"{bl} | {nxt}" if nxt and not nxt.startswith("note:") else bl
                        break
                if snippet is None:
                    snippet = current_block_lines[0]
                per_test_failure[current_failed_test] = redact(snippet)
            current_failed_test = None
            current_block_lines = []

        for line in lines:
            stripped = line.strip()
            m = TEST_LINE_RE.match(stripped)
            if m:
                flush_block()
                in_failures_summary = False
                name, status = m.group(1), m.group(2)
                if status == "ok":
                    passed.append(name)
                elif status == "FAILED":
                    if name not in failed:
                        failed.append(name)
                elif status == "ignored":
                    ignored.append(name)
                continue
            hdr = FAILURE_HEADER_RE.match(stripped)
            if hdr:
                flush_block()
                in_failures_summary = False
                current_failed_test = hdr.group(1)
                continue
            if line == "failures:":
                flush_block()
                in_failures_summary = True
                continue
            if in_failures_summary:
                if stripped == "":
                    continue
                if stripped.startswith("test result:"):
                    in_failures_summary = False
                    continue
                m_fail = re.match(r"^    ([A-Za-z0-9_:]+)$", line)
                if m_fail:
                    fail_name = m_fail.group(1)
                    if fail_name not in failed:
                        failed.append(fail_name)
                    continue
                in_failures_summary = False
            if current_failed_test is not None:
                if stripped != "":
                    current_block_lines.append(stripped)
                continue
            if global_error is None and ("error[" in stripped or "panicked at" in stripped):
                global_error = redact(stripped)
        flush_block()
    return passed, failed, ignored, per_test_failure, global_error

b_pass, b_fail, b_ign, b_per_err, b_err = parse_cargo_log(backend_log)
n_pass, n_fail, n_ign, n_per_err, n_err = parse_cargo_log(native_log)
w_pass, w_fail, w_ign, w_per_err, w_err = parse_cargo_log(web_log)

def single_test_cell(rc: int, test_name: str, passed_list, failed_list, per_err, global_err):
    if test_name in failed_list:
        return "failed", per_err.get(test_name) or global_err or f"test {test_name} FAILED"
    if test_name in passed_list:
        return "passed", None
    if rc != 0:
        return "failed", global_err or f"crate test runner failed (exit {rc}) before executing {test_name}"
    return "unrun", None

is_unix = any(tok in host_target for tok in ("linux", "darwin", "bsd"))
is_windows = "windows" in host_target

headless_st, headless_div = single_test_cell(
    native_rc, "headless_host_presenter_coverage_and_fault_propagation", n_pass, n_fail, n_per_err, n_err
)
rt_st, rt_div = single_test_cell(
    native_rc, "render_thread_host_presenter_coverage_and_fault_propagation", n_pass, n_fail, n_per_err, n_err
)
native_pty_test = "unix_pty_hosts::native_tty_pty_host_presenter_coverage_escape_detector_and_failing_control"
crossterm_pty_test = "unix_pty_hosts::crossterm_pty_host_presenter_coverage_escape_detector_and_failing_control"
if is_unix:
    native_pty_st, native_pty_div = single_test_cell(
        native_rc, native_pty_test, n_pass, n_fail, n_per_err, n_err
    )
    crossterm_pty_st, crossterm_pty_div = single_test_cell(
        native_rc, crossterm_pty_test, n_pass, n_fail, n_per_err, n_err
    )
else:
    native_pty_st, native_pty_div = "unrun", None
    crossterm_pty_st, crossterm_pty_div = "unrun", None

fc_native_test = "failing_controls_detect_cell_divergence_and_host_escape"
fc_web_test = "web_failing_control_detects_single_cell_divergence"
fc_n_st, fc_n_div = single_test_cell(native_rc, fc_native_test, n_pass, n_fail, n_per_err, n_err)
fc_w_st, fc_w_div = single_test_cell(web_rc, fc_web_test, w_pass, w_fail, w_per_err, w_err)
if fc_n_st == "passed" and fc_w_st == "passed":
    fc_st, fc_div = "passed", None
elif fc_n_st == "failed" or fc_w_st == "failed":
    fc_st, fc_div = "failed", fc_n_div or fc_w_div
else:
    fc_st, fc_div = "unrun", None

backend_st = "passed" if (backend_rc == 0 and len(b_pass) > 0 and not b_fail) else (
    "failed" if (backend_rc != 0 or b_fail) else "unrun"
)
backend_div = (
    next((b_per_err.get(t) for t in b_fail if t in b_per_err), None)
    or b_err
    if backend_st == "failed"
    else None
)

web_expected_tests = [
    "web_step_program_presenter_coverage_and_oracle_parity",
    "web_step_program_default_web_presenter_matches_oracle",
    "web_step_program_propagates_presenter_failures_and_completes_teardown",
]
web_failed = [t for t in web_expected_tests if t in w_fail]
web_passed = [t for t in web_expected_tests if t in w_pass]
if web_failed or (web_rc != 0 and len(web_passed) < len(web_expected_tests)):
    web_st = "failed"
    web_div = (
        next((w_per_err.get(t) for t in web_failed if t in w_per_err), None)
        or w_err
        or f"ftui-web test runner exited {web_rc}"
    )
elif len(web_passed) == len(web_expected_tests):
    web_st, web_div = "passed", None
else:
    web_st, web_div = "unrun", None

cells = [
    {
        "cell": "ftui-backend-presenter-contract",
        "crate": "ftui-backend",
        "features": "default",
        "runnable_on_host": True,
        "status": backend_st,
        "expected": "BackendPresenter default sanitization (Strip/SgrOnly/Raw) and defaults pass",
        "observed_tests": {"passed": b_pass, "failed": b_fail},
        "first_divergence": backend_div,
    },
    {
        "cell": "headless-program-host",
        "crate": "ftui",
        "features": "default,render-thread",
        "runnable_on_host": True,
        "status": headless_st,
        "expected": "Setup resize/screen_mode, minimal presenter height fallback, oracle-identical AltScreen+Inline frames, sanitized logs, OSC52, teardown, Present/Log/Osc52/Flush/BeginShutdown fault propagation, and zero subprocess stdout/stderr escape",
        "observed_tests": {
            "passed": [t for t in n_pass if t == "headless_host_presenter_coverage_and_fault_propagation"],
            "failed": [t for t in n_fail if t == "headless_host_presenter_coverage_and_fault_propagation"],
        },
        "first_divergence": headless_div,
    },
    {
        "cell": "render-thread-program-host",
        "crate": "ftui",
        "features": "default,render-thread",
        "runnable_on_host": True,
        "status": rt_st,
        "expected": "Mode B RenderThreadPresenter VT-decoded AltScreen frames match oracle, Inline logs sanitized + resized, OSC52 emitted, background write error propagates exact sink message, and zero subprocess stdout/stderr escape",
        "observed_tests": {
            "passed": [t for t in n_pass if t == "render_thread_host_presenter_coverage_and_fault_propagation"],
            "failed": [t for t in n_fail if t == "render_thread_host_presenter_coverage_and_fault_propagation"],
        },
        "first_divergence": rt_div,
    },
    {
        "cell": "native-tty-unix-pty-host",
        "crate": "ftui",
        "features": "default,render-thread",
        "runnable_on_host": is_unix,
        "status": native_pty_st,
        "expected": "Live PTY Program::with_native_backend_presenter & open_with_presenter match oracle across resize, zero escaped fixture/CSI bytes in PTY, all 5 presenter faults propagate, and leak control caught",
        "observed_tests": {
            "passed": [t for t in n_pass if t == native_pty_test],
            "failed": [t for t in n_fail if t == native_pty_test],
        },
        "reason": None if is_unix else "requires Unix target for ftui-tty native PTY host",
        "first_divergence": native_pty_div,
    },
    {
        "cell": "crossterm-unix-pty-host",
        "crate": "ftui",
        "features": "default,render-thread",
        "runnable_on_host": is_unix,
        "status": crossterm_pty_st,
        "expected": "Live PTY Program::with_config_presenter matches oracle across resize, zero escaped fixture/CSI bytes in PTY, all 5 presenter faults propagate, and leak control caught",
        "observed_tests": {
            "passed": [t for t in n_pass if t == crossterm_pty_test],
            "failed": [t for t in n_fail if t == crossterm_pty_test],
        },
        "reason": None if is_unix else "requires Unix PTY harness for crossterm Unix cell",
        "first_divergence": crossterm_pty_div,
    },
    {
        "cell": "web-step-program-host",
        "crate": "ftui-web",
        "features": "default",
        "runnable_on_host": True,
        "status": web_st,
        "expected": "StepProgram::with_presenter, with_backend & new match oracle across resize, sanitize logs, route geometry markers, recover cleanly after transient present_ui error, run on_error Cmd::Batch, call flush+begin_shutdown, propagate Present/Log/Flush/BeginShutdown faults, and emit zero subprocess stdout/stderr escapes",
        "observed_tests": {"passed": web_passed, "failed": web_failed},
        "first_divergence": web_div,
    },
    {
        "cell": "failing-controls",
        "crate": "ftui+ftui-web",
        "features": "default,render-thread",
        "runnable_on_host": True,
        "status": fc_st,
        "expected": "Injected 1-cell mutation, plain leak, ANSI-interleaved leak, and stray CSI sync-output escape all fail loudly with exact first divergence coordinates/byte offset",
        "observed_tests": {
            "passed": [t for t in (n_pass + w_pass) if t in (fc_native_test, fc_web_test)],
            "failed": [t for t in (n_fail + w_fail) if t in (fc_native_test, fc_web_test)],
        },
        "first_divergence": fc_div,
    },
    {
        "cell": "windows-crossterm-live-console",
        "crate": "ftui",
        "features": "default",
        "runnable_on_host": False,
        "status": "unrun",
        "expected": "Live Windows ConPTY execution of Program::open_with_presenter / with_config_presenter",
        "observed_tests": {"passed": [], "failed": []},
        "reason": (
            "no Windows ConPTY harness test implemented yet on this Windows runner"
            if is_windows
            else "no native Windows ConPTY execution host in this runner (compile-only verification available via x86_64-pc-windows-gnu cross-check)"
        ),
        "first_divergence": None,
    },
    {
        "cell": "wasm32-browser-step-program",
        "crate": "ftui-web",
        "features": "default",
        "runnable_on_host": False,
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
runnable_unrun = [c["cell"] for c in cells if c["runnable_on_host"] and c["status"] == "unrun"]

first_div = next((c["first_divergence"] for c in cells if c["first_divergence"]), None)
if first_div is None and failed_cells > 0:
    first_div = f"failed cells: {[c['cell'] for c in cells if c['status'] == 'failed']}"
elif first_div is None and runnable_unrun:
    first_div = f"expected runnable cells were unrun: {runnable_unrun}"

overall = (
    "pass_with_unrun_cross_host_cells"
    if (failed_cells == 0 and not runnable_unrun)
    else "fail"
)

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
    "redaction_policy": "repo_relative_paths_only; home_and_root_paths_redacted; credentials_and_tokens_redacted; no_env_values_or_hostnames_recorded",
    "case_counts": {
        "matrix_cells": {
            "passed": passed_cells,
            "failed": failed_cells,
            "unrun": unrun_cells,
        },
        "unit_and_integration_tests": {
            "passed": len(b_pass) + len(n_pass) + len(w_pass),
            "failed": len(b_fail) + len(n_fail) + len(w_fail),
            "ignored_child_entry_points": len(b_ign) + len(n_ign) + len(w_ign),
        },
    },
    "expected": "All runnable host cells pass oracle frame comparison, host-output escape detection, presenter fault propagation, and failing controls; non-host cells reported honestly as unrun",
    "observed": {
        "overall": overall,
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
    "overall": overall,
    "case_counts": report["case_counts"],
    "first_divergence": first_div,
}, indent=2))

if overall != "pass_with_unrun_cross_host_cells":
    sys.exit(1)
PY

REDACTED_REPORT="$("$E2E_PYTHON" - "$PROJECT_ROOT" "$REPORT_JSON" <<'PY'
import re, sys
root, s = sys.argv[1], sys.argv[2]
for pat, repl in [
    (re.escape(root), "<repo>"),
    (r"/(?:home|Users)/[^/\s\"']+", "/<redacted-home>"),
    (r"/root(?=/|\s|\"|'|$)", "/<redacted-root>"),
    (r"[A-Za-z]:[/\\]Users[/\\][^/\\\s\"']+", "<redacted-win-home>"),
]:
    s = re.sub(pat, repl, s)
print(s)
PY
)"

if (( BACKEND_RC != 0 || NATIVE_RC != 0 || WEB_RC != 0 || REPORT_RC != 0 )); then
    log_error "UCR-11 presenter host qualification FAILED (backend=$BACKEND_RC native=$NATIVE_RC web=$WEB_RC report=$REPORT_RC); report=$REDACTED_REPORT"
    exit 1
fi

log_info "UCR-11 presenter host qualification PASSED on all runnable cells; report=$REDACTED_REPORT"
exit 0
