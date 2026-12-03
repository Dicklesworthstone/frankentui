#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${1:-${ROOT_DIR}/target/doctor_frankentui_coverage}"
THRESHOLDS_TOML="${ROOT_DIR}/crates/doctor_frankentui/coverage/thresholds.toml"
SUMMARY_JSON="${OUT_DIR}/coverage_summary.json"
GATE_JSON="${OUT_DIR}/coverage_gate_report.json"
GATE_TXT="${OUT_DIR}/coverage_gate_report.txt"
OBJECTS_JSON="${OUT_DIR}/complete_executed_objects.json"
COV_TARGET_DIR="${DOCTOR_COV_TARGET_DIR:-${ROOT_DIR}/target/doctor_frankentui_cov_target}"
COV_WORK_DIR="${DOCTOR_COV_WORK_DIR:-${ROOT_DIR}/target/doctor_frankentui_ci/coverage}"
RUN_TAG="$(date +%Y%m%d_%H%M%S)_$$"
PROFRAW_DIR="${COV_WORK_DIR}/profraw_${RUN_TAG}"
PROFDATA_FILE="${COV_WORK_DIR}/doctor_frankentui.profdata"
export TMPDIR="${DOCTOR_COV_TMPDIR:-${COV_WORK_DIR}/tmp}"
export CARGO_INCREMENTAL=0

mkdir -p "${OUT_DIR}" "${COV_TARGET_DIR}" "${COV_WORK_DIR}" "${PROFRAW_DIR}" "${TMPDIR}"
touch "${COV_TARGET_DIR}/.sbh-protect" "${COV_WORK_DIR}/.sbh-protect"

require_command() {
  local command="$1"
  local hint="$2"
  if ! command -v "${command}" >/dev/null 2>&1; then
    echo "[coverage] missing required command: ${command} (${hint})" >&2
    exit 2
  fi
}

require_command "python3" "install Python 3"
require_command "cargo" "install Rust/Cargo toolchain"
require_command "rustc" "install Rust/Cargo toolchain"

RUST_SYSROOT="$(rustc --print sysroot)"
RUST_HOST="$(rustc -vV | sed -n 's/^host: //p')"
LLVM_BIN_DIR="${RUST_SYSROOT}/lib/rustlib/${RUST_HOST}/bin"

LLVM_PROFDATA=""
if [[ -x "${LLVM_BIN_DIR}/llvm-profdata" ]]; then
  LLVM_PROFDATA="${LLVM_BIN_DIR}/llvm-profdata"
elif command -v llvm-profdata >/dev/null 2>&1; then
  LLVM_PROFDATA="$(command -v llvm-profdata)"
fi

LLVM_COV=""
if [[ -x "${LLVM_BIN_DIR}/llvm-cov" ]]; then
  LLVM_COV="${LLVM_BIN_DIR}/llvm-cov"
elif command -v llvm-cov >/dev/null 2>&1; then
  LLVM_COV="$(command -v llvm-cov)"
fi

if [[ -z "${LLVM_PROFDATA}" || -z "${LLVM_COV}" ]]; then
  echo "[coverage] llvm-profdata and llvm-cov are required (install rustup component llvm-tools-preview)" >&2
  exit 2
fi

python3 - <<'PY'
import sys

if sys.version_info >= (3, 11):
    raise SystemExit(0)

try:
    import tomli  # noqa: F401
except ModuleNotFoundError:
    raise SystemExit(
        "[coverage] Python < 3.11 detected and module 'tomli' is missing. "
        "Install tomli (python3 -m pip install tomli) or use Python 3.11+."
    )
PY

COV_RUSTFLAGS="${RUSTFLAGS:-} -C instrument-coverage -Z coverage-options=branch -C debuginfo=0"
COV_RUSTFLAGS_CONFIG="$(python3 - "${COV_RUSTFLAGS}" <<'PY'
import json, shlex, sys
tokens = shlex.split(sys.argv[1])
print("build.rustflags=" + json.dumps(tokens))
PY
)"

echo "[coverage] discovering complete executed object set for doctor_frankentui (cold or warm cache)"
python3 - "${ROOT_DIR}" "${COV_TARGET_DIR}" "${COV_RUSTFLAGS}" "${COV_RUSTFLAGS_CONFIG}" "${OBJECTS_JSON}" <<'PY'
import json
import os
import subprocess
import sys
from pathlib import Path

root_dir = Path(sys.argv[1])
target_dir = sys.argv[2]
cov_rustflags = sys.argv[3]
cov_rustflags_config = sys.argv[4]
objects_json_path = Path(sys.argv[5])

env = os.environ.copy()
probe_env = env.copy()
probe_env["RCH_CARGO_WRAPPER_BYPASS"] = "1"
bypass_ok = (
    env.get("RCH_CARGO_WRAPPER_BYPASS") != "0"
    and subprocess.run(
        ["cargo", "-V"],
        cwd=root_dir,
        env=probe_env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    ).returncode
    == 0
)
if bypass_ok:
    env["RCH_CARGO_WRAPPER_BYPASS"] = "1"
else:
    env.pop("RCH_CARGO_WRAPPER_BYPASS", None)
    env.setdefault("RCH_QUEUE_WHEN_BUSY", "1")
env["CARGO_TARGET_DIR"] = target_dir
# Pass coverage flags via --config build.rustflags (which RCH forwards verbatim)
# and clear RUSTFLAGS so it cannot override build.rustflags locally.
env.pop("RUSTFLAGS", None)
env["DOCTOR_REAL_TOOL_INTEGRATION"] = "1"

proc = subprocess.run(
    [
        "cargo",
        "test",
        "-p",
        "doctor_frankentui",
        "--all-targets",
        "--no-run",
        "--message-format=json",
        "--config",
        cov_rustflags_config,
    ],
    cwd=root_dir,
    env=env,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
    check=False,
)
if proc.returncode != 0:
    if proc.stderr:
        sys.stderr.write(proc.stderr)
    if proc.stdout:
        sys.stderr.write(proc.stdout)
    raise subprocess.CalledProcessError(proc.returncode, proc.args)


def resolve_local_executable(raw_exe: str, local_target: Path) -> str | None:
    direct = Path(raw_exe)
    if direct.is_file():
        return str(direct)
    # RCH rewrites CARGO_TARGET_DIR on remote workers (e.g. .rch-target-<worker>-pool-<hash>/debug/...)
    # and retrieves built executables back into local_target/debug/...
    marker = "/debug/"
    if marker in raw_exe:
        candidate = local_target / "debug" / raw_exe.split(marker, 1)[1]
        if candidate.is_file():
            return str(candidate)
    return None


local_target_path = Path(target_dir)
executables: list[str] = []
test_executables: list[str] = []
bin_executable: str | None = None
seen: set[str] = set()
seen_tests: set[str] = set()
# RCH forwards remote command output on stderr in some configurations, so inspect
# both stdout and stderr for Cargo's `--message-format=json` compiler-artifact lines.
for stream_text in (proc.stdout, proc.stderr):
    for line in stream_text.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(msg, dict) or msg.get("reason") != "compiler-artifact":
            continue
        pkg_id = msg.get("package_id", "")
        if "doctor_frankentui" not in pkg_id:
            continue
        raw_exe = msg.get("executable")
        if not raw_exe:
            continue
        exe = resolve_local_executable(raw_exe, local_target_path)
        if not exe:
            continue
        if exe not in seen:
            seen.add(exe)
            executables.append(exe)
        profile = msg.get("profile") or {}
        target = msg.get("target") or {}
        if profile.get("test") is True and exe not in seen_tests:
            seen_tests.add(exe)
            test_executables.append(exe)
        elif (
            profile.get("test") is False
            and target.get("name") == "doctor_frankentui"
            and "bin" in (target.get("kind") or [])
        ):
            bin_executable = exe

if bin_executable is None:
    fallback_bin = local_target_path / "debug" / "doctor_frankentui"
    if fallback_bin.is_file():
        bin_executable = str(fallback_bin)
        if bin_executable not in seen:
            seen.add(bin_executable)
            executables.append(bin_executable)

if not executables or not test_executables:
    raise SystemExit("[coverage] failed to discover any doctor_frankentui test/bin executables")

payload = {
    "package": "doctor_frankentui",
    "target_dir": target_dir,
    "rustflags": cov_rustflags.strip(),
    "executable_count": len(executables),
    "executables": executables,
    "test_executable_count": len(test_executables),
    "test_executables": test_executables,
    "bin_executable": bin_executable,
}
objects_json_path.write_text(json.dumps(payload, indent=2) + "\n")
print(
    f"[coverage] discovered {len(executables)} instrumented executables "
    f"({len(test_executables)} test binaries) -> {objects_json_path}"
)
PY

echo "[coverage] executing doctor_frankentui unit + integration test suite with DOCTOR_REAL_TOOL_INTEGRATION=1"
if [[ "${RCH_CARGO_WRAPPER_BYPASS:-}" != "0" ]] && RCH_CARGO_WRAPPER_BYPASS=1 cargo -V >/dev/null 2>&1; then
  env -u RUSTFLAGS \
    RCH_CARGO_WRAPPER_BYPASS=1 \
    CARGO_TARGET_DIR="${COV_TARGET_DIR}" \
    DOCTOR_REAL_TOOL_INTEGRATION=1 \
    LLVM_PROFILE_FILE="${PROFRAW_DIR}/doctor-%p-%m.profraw" \
    cargo test -p doctor_frankentui --all-targets --config "${COV_RUSTFLAGS_CONFIG}"
else
  # Under RCH, `cargo test` executes on a remote worker whose .profraw files would not be
  # written to local PROFRAW_DIR. Run the RCH-compiled, locally retrieved instrumented test
  # executables directly on this host so local real tools and local .profraw collection work.
  python3 - "${ROOT_DIR}" "${COV_TARGET_DIR}" "${PROFRAW_DIR}" "${OBJECTS_JSON}" <<'PY'
import json
import os
import subprocess
import sys
from pathlib import Path

root_dir = Path(sys.argv[1])
target_dir = sys.argv[2]
profraw_dir = sys.argv[3]
objects_payload = json.loads(Path(sys.argv[4]).read_text())
test_executables = objects_payload["test_executables"]
bin_executable = objects_payload.get("bin_executable")
crate_dir = root_dir / "crates" / "doctor_frankentui"

env = os.environ.copy()
env["CARGO_MANIFEST_DIR"] = str(crate_dir)
env["CARGO_TARGET_DIR"] = target_dir
env["DOCTOR_REAL_TOOL_INTEGRATION"] = "1"
env["LLVM_PROFILE_FILE"] = f"{profraw_dir}/doctor-%p-%m.profraw"
if bin_executable:
    env["CARGO_BIN_EXE_doctor_frankentui"] = bin_executable

for idx, exe in enumerate(test_executables, 1):
    print(f"[coverage] ({idx}/{len(test_executables)}) running {Path(exe).name}", flush=True)
    subprocess.run([exe], cwd=crate_dir, env=env, check=True)
PY
fi

echo "[coverage] merging profraw files and exporting branch+line+function coverage summary"
python3 - "${LLVM_PROFDATA}" "${LLVM_COV}" "${PROFRAW_DIR}" "${PROFDATA_FILE}" "${OBJECTS_JSON}" "${ROOT_DIR}/crates/doctor_frankentui/src" "${SUMMARY_JSON}" <<'PY'
import json
import subprocess
import sys
from pathlib import Path

llvm_profdata = sys.argv[1]
llvm_cov = sys.argv[2]
profraw_dir = Path(sys.argv[3])
profdata_file = Path(sys.argv[4])
objects_json = Path(sys.argv[5])
source_scope = sys.argv[6]
summary_json = Path(sys.argv[7])

profraw_files = sorted(str(p) for p in profraw_dir.glob("*.profraw"))
if not profraw_files:
    raise SystemExit(f"[coverage] no .profraw files produced in {profraw_dir}")

subprocess.run(
    [llvm_profdata, "merge", "-sparse", *profraw_files, "-o", str(profdata_file)],
    check=True,
)

objects_payload = json.loads(objects_json.read_text())
executables = objects_payload["executables"]

cov_cmd = [
    llvm_cov,
    "export",
    "--format=text",
    "--summary-only",
    f"--instr-profile={profdata_file}",
]
for idx, exe in enumerate(executables):
    if idx == 0:
        cov_cmd.append(exe)
    else:
        cov_cmd.extend(["-object", exe])
cov_cmd.append(source_scope)

res = subprocess.run(cov_cmd, stdout=subprocess.PIPE, text=True, check=True)
summary_json.write_text(res.stdout)
PY

python3 - "${THRESHOLDS_TOML}" "${SUMMARY_JSON}" "${GATE_JSON}" "${GATE_TXT}" "${OBJECTS_JSON}" <<'PY'
import json
import sys
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    try:
        import tomli as tomllib  # type: ignore
    except ModuleNotFoundError as exc:  # pragma: no cover
        raise SystemExit(
            "[coverage] Python TOML parser unavailable. Install tomli or use Python 3.11+."
        ) from exc

thresholds_path = Path(sys.argv[1])
summary_path = Path(sys.argv[2])
gate_json_path = Path(sys.argv[3])
gate_txt_path = Path(sys.argv[4])
objects_json_path = Path(sys.argv[5])

thresholds = tomllib.loads(thresholds_path.read_text())
summary = json.loads(summary_path.read_text())
objects_payload = json.loads(objects_json_path.read_text())
root = summary["data"][0]
files = root["files"]


def percent(summary_obj: dict, metric: str) -> float:
    return float(summary_obj[metric]["percent"])


def normalize_path(path: str) -> str:
    return path.replace("\\", "/")


def path_matches(pattern: str, candidate_path: str) -> bool:
    normalized_pattern = normalize_path(pattern.strip()).lstrip("./")
    normalized_candidate = normalize_path(candidate_path)

    if "/" in normalized_pattern:
        return normalized_candidate.endswith(f"/{normalized_pattern}") or normalized_candidate == normalized_pattern

    return Path(normalized_candidate).name == normalized_pattern


def aggregate_group(group_files: list[str], metric: str) -> float:
    selected_paths: set[str] = set()

    for raw_pattern in group_files:
        pattern = raw_pattern.strip()
        if not pattern:
            continue

        matches = sorted(
            {
                normalize_path(file_entry["filename"])
                for file_entry in files
                if path_matches(pattern, file_entry["filename"])
            }
        )

        if not matches:
            raise RuntimeError(f"group pattern did not match any files: {pattern}")

        if len(matches) > 1:
            raise RuntimeError(
                f"ambiguous group file pattern '{pattern}' matched multiple files: {matches}. "
                "Use a more specific repo-relative path like "
                "'crates/doctor_frankentui/src/<file>.rs'."
            )

        selected_paths.update(matches)

    covered = 0
    count = 0

    for file_entry in files:
        filename = normalize_path(file_entry["filename"])
        if filename not in selected_paths:
            continue
        metric_summary = file_entry["summary"][metric]
        covered += int(metric_summary["covered"])
        count += int(metric_summary["count"])

    if count == 0:
        if metric == "branches":
            # Files with no branches should not fail per-module coverage floors.
            return 100.0
        raise RuntimeError(
            f"group has zero tracked elements for metric={metric} files={group_files}"
        )

    return covered * 100.0 / count


def evaluate_scope(scope_name: str, observed: dict[str, float], required: dict[str, float]):
    rows = []
    for metric, min_value in required.items():
        got = observed[metric]
        ok = got >= float(min_value)
        rows.append(
            {
                "metric": metric,
                "required": float(min_value),
                "observed": got,
                "pass": ok,
            }
        )
    return {"scope": scope_name, "checks": rows}

results = []
failed = False

raw_total = thresholds["total"]
required_total = {
    metric: float(raw_total[metric])
    for metric in ("lines", "branches", "functions")
    if metric in raw_total
}
observed_total = {
    "lines": percent(root["totals"], "lines"),
    "branches": percent(root["totals"], "branches"),
    "functions": percent(root["totals"], "functions"),
}
results.append(evaluate_scope("total", observed_total, required_total))

for group_name, group_cfg in thresholds["group"].items():
    observed_group = {
        "lines": aggregate_group(group_cfg["files"], "lines"),
        "branches": aggregate_group(group_cfg["files"], "branches"),
        "functions": aggregate_group(group_cfg["files"], "functions"),
    }
    required_group = {
        "lines": float(group_cfg["lines"]),
        "branches": float(group_cfg["branches"]),
        "functions": float(group_cfg["functions"]),
    }
    results.append(evaluate_scope(f"group:{group_name}", observed_group, required_group))

for scope in results:
    for row in scope["checks"]:
        if not row["pass"]:
            failed = True

report = {
    "status": "failed" if failed else "passed",
    "summary_path": str(summary_path),
    "thresholds_path": str(thresholds_path),
    "complete_executed_objects_path": str(objects_json_path),
    "executable_count": objects_payload.get("executable_count", 0),
    "scopes": results,
}

gate_json_path.write_text(json.dumps(report, indent=2) + "\n")

lines = []
lines.append(f"status={report['status']}")
lines.append(f"summary_path={summary_path}")
lines.append(f"complete_executed_objects_path={objects_json_path}")
for scope in results:
    lines.append(f"[{scope['scope']}]")
    for row in scope["checks"]:
        verdict = "PASS" if row["pass"] else "FAIL"
        lines.append(
            f"{row['metric']}: {verdict} observed={row['observed']:.3f}% required={row['required']:.3f}%"
        )

gate_txt_path.write_text("\n".join(lines) + "\n")
print("\n".join(lines))

if failed:
    sys.exit(1)
PY

echo "[coverage] complete executed objects: ${OBJECTS_JSON}"
echo "[coverage] coverage summary: ${SUMMARY_JSON}"
echo "[coverage] gate report (json): ${GATE_JSON}"
echo "[coverage] gate report (txt): ${GATE_TXT}"
