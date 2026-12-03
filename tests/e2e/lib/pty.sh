#!/bin/bash
set -euo pipefail

PTY_CANONICALIZE="${PTY_CANONICALIZE:-0}"
PTY_CANONICALIZE_BIN="${PTY_CANONICALIZE_BIN:-}"
PTY_CANONICALIZE_BUILT="${PTY_CANONICALIZE_BUILT:-}"

pty_timestamp() {
    if declare -f e2e_timestamp >/dev/null 2>&1; then
        e2e_timestamp
        return 0
    fi
    date -Iseconds
}

pty_run_cargo() {
    if [[ "${RCH_CARGO_WRAPPER_BYPASS:-}" != "0" ]] && RCH_CARGO_WRAPPER_BYPASS=1 cargo -V >/dev/null 2>&1; then
        RCH_CARGO_WRAPPER_BYPASS=1 cargo "$@"
    else
        env -u RCH_CARGO_WRAPPER_BYPASS RCH_QUEUE_WHEN_BUSY="${RCH_QUEUE_WHEN_BUSY:-1}" cargo "$@"
    fi
}

resolve_canonicalize_bin() {
    if [[ -n "${PTY_CANONICALIZE_BIN:-}" && -x "$PTY_CANONICALIZE_BIN" ]]; then
        echo "$PTY_CANONICALIZE_BIN"
        return 0
    fi

    local target_dir="${CARGO_TARGET_DIR:-}"
    if [[ -z "$target_dir" ]]; then
        target_dir="$(cd "$PROJECT_ROOT" && pty_run_cargo metadata --format-version=1 --no-deps 2>/dev/null | jq -er '.target_directory')" || target_dir="$PROJECT_ROOT/target"
    fi
    local debug_bin="$target_dir/debug/pty_canonicalize"
    local release_bin="$target_dir/release/pty_canonicalize"
    if [[ -x "$debug_bin" ]]; then
        echo "$debug_bin"
        return 0
    fi
    if [[ -x "$release_bin" ]]; then
        echo "$release_bin"
        return 0
    fi

    if [[ "$PTY_CANONICALIZE" != "1" ]]; then
        return 1
    fi

    if [[ -n "${PTY_CANONICALIZE_BUILT:-}" ]]; then
        return 1
    fi

    if ! command -v cargo >/dev/null 2>&1; then
        return 1
    fi

    (cd "$PROJECT_ROOT" && pty_run_cargo build -q -p ftui-pty --bin pty_canonicalize) || return 1
    PTY_CANONICALIZE_BUILT=1

    if [[ -x "$debug_bin" ]]; then
        echo "$debug_bin"
        return 0
    fi
    if [[ -x "$release_bin" ]]; then
        echo "$release_bin"
        return 0
    fi

    return 1
}

pty_canonicalize_file() {
    local input_file="$1"
    local output_file="$2"
    local cols="$3"
    local rows="$4"
    shift 4 || true
    local bin
    if ! bin="$(resolve_canonicalize_bin)"; then
        return 1
    fi
    # shellcheck disable=SC2086
    "$bin" --input "$input_file" --output "$output_file" --cols "$cols" --rows "$rows" ${PTY_CANONICALIZE_ARGS:-} "$@"
}

pty_record_metadata() {
    local output_file="$1"
    local exit_code="$2"
    local cols="$3"
    local rows="$4"
    local jsonl="${PTY_JSONL:-}"
    if [[ -z "$jsonl" ]]; then
        if [[ -z "${E2E_LOG_DIR:-}" ]]; then
            return 0
        fi
        jsonl="$E2E_LOG_DIR/pty_metadata.jsonl"
    fi

    mkdir -p "$(dirname "$jsonl")"

    local canonical_file="${PTY_CANONICAL_FILE:-}"
    local output_bytes=0
    local canonical_bytes=0
    if [[ -f "$output_file" ]]; then
        output_bytes=$(wc -c < "$output_file" | tr -d ' ')
    fi
    if [[ -n "$canonical_file" && -f "$canonical_file" ]]; then
        canonical_bytes=$(wc -c < "$canonical_file" | tr -d ' ')
    fi

    local output_sha=""
    local canonical_sha=""
    if command -v sha256sum >/dev/null 2>&1; then
        if [[ -f "$output_file" ]]; then
            output_sha=$(sha256sum "$output_file" | awk '{print $1}')
        fi
        if [[ -n "$canonical_file" && -f "$canonical_file" ]]; then
            canonical_sha=$(sha256sum "$canonical_file" | awk '{print $1}')
        fi
    fi

    local test_name="${PTY_TEST_NAME:-}"
    if [[ -z "$test_name" ]]; then
        test_name="$(basename "$output_file")"
    fi

    if command -v jq >/dev/null 2>&1; then
        jq -nc \
            --arg timestamp "$(pty_timestamp)" \
            --arg test_name "$test_name" \
            --arg output_file "$output_file" \
            --arg canonical_file "$canonical_file" \
            --arg term "${TERM:-}" \
            --arg colorterm "${COLORTERM:-}" \
            --arg no_color "${NO_COLOR:-}" \
            --arg output_sha "$output_sha" \
            --arg canonical_sha "$canonical_sha" \
            --argjson output_bytes "$output_bytes" \
            --argjson canonical_bytes "$canonical_bytes" \
            --argjson cols "$cols" \
            --argjson rows "$rows" \
            --argjson exit_code "$exit_code" \
            '{timestamp:$timestamp,test_name:$test_name,output_file:$output_file,canonical_file:$canonical_file,cols:$cols,rows:$rows,exit_code:$exit_code,output_bytes:$output_bytes,canonical_bytes:$canonical_bytes,output_sha256:$output_sha,canonical_sha256:$canonical_sha,term:$term,colorterm:$colorterm,no_color:$no_color}' \
            >> "$jsonl"
    else
        printf '{"timestamp":"%s","test_name":"%s","output_file":"%s","canonical_file":"%s","cols":%s,"rows":%s,"exit_code":%s,"output_bytes":%s,"canonical_bytes":%s,"output_sha256":"%s","canonical_sha256":"%s","term":"%s","colorterm":"%s","no_color":"%s"}\n' \
            "$(pty_timestamp)" "$test_name" "$output_file" "$canonical_file" "$cols" "$rows" "$exit_code" "$output_bytes" "$canonical_bytes" "$output_sha" "$canonical_sha" "${TERM:-}" "${COLORTERM:-}" "${NO_COLOR:-}" \
            >> "$jsonl"
    fi

    if declare -f jsonl_pty_capture >/dev/null 2>&1; then
        jsonl_pty_capture "$output_file" "$cols" "$rows" "$exit_code" "$canonical_file"
    fi
}

pty_run() {
    local output_file="$1"
    shift

    if [[ -z "${E2E_PYTHON:-}" ]]; then
        echo "E2E_PYTHON is not set (python3/python not found)" >&2
        return 1
    fi

    local timeout="${PTY_TIMEOUT:-5}"
    local send_data="${PTY_SEND:-}"
    local send_file="${PTY_SEND_FILE:-}"
    local send_sequence="${PTY_SEND_SEQUENCE:-}"
    local send_after_output="${PTY_SEND_AFTER_OUTPUT:-}"
    local send_delay_ms="${PTY_SEND_DELAY_MS:-0}"
    local cols="${PTY_COLS:-80}"
    local rows="${PTY_ROWS:-24}"
    local drain_timeout_ms="${PTY_DRAIN_TIMEOUT_MS:-200}"
    local terminate_grace_ms="${PTY_TERMINATE_GRACE_MS:-300}"
    local read_poll_ms="${PTY_READ_POLL_MS:-50}"
    local read_chunk="${PTY_READ_CHUNK:-4096}"
    local retries="${PTY_RETRIES:-1}"
    local retry_delay_ms="${PTY_RETRY_DELAY_MS:-100}"
    local min_bytes="${PTY_MIN_BYTES:-0}"

    local attempt=1
    local exit_code=0
    while [[ "$attempt" -le "$retries" ]]; do
        if PTY_OUTPUT="$output_file" \
            PTY_TIMEOUT="$timeout" \
            PTY_SEND="$send_data" \
            PTY_SEND_FILE="$send_file" \
            PTY_SEND_SEQUENCE="$send_sequence" \
            PTY_SEND_AFTER_OUTPUT="$send_after_output" \
            PTY_SEND_DELAY_MS="$send_delay_ms" \
            PTY_COLS="$cols" \
            PTY_ROWS="$rows" \
            PTY_DRAIN_TIMEOUT_MS="$drain_timeout_ms" \
            PTY_TERMINATE_GRACE_MS="$terminate_grace_ms" \
            PTY_READ_POLL_MS="$read_poll_ms" \
            PTY_READ_CHUNK="$read_chunk" \
            "$E2E_PYTHON" - "$@" <<'PY'
import codecs
import json
import os
import pty
import select
import subprocess
import sys
import time
import signal

cmd = sys.argv[1:]
if not cmd:
    print("No command provided", file=sys.stderr)
    sys.exit(2)

output_path = os.environ.get("PTY_OUTPUT")
if not output_path:
    print("PTY_OUTPUT not set", file=sys.stderr)
    sys.exit(2)

timeout = float(os.environ.get("PTY_TIMEOUT", "5"))
raw_send = os.environ.get("PTY_SEND", "")
send_file = os.environ.get("PTY_SEND_FILE", "")
send_sequence_raw = os.environ.get("PTY_SEND_SEQUENCE", "")
# Literal UTF-8 readiness bytes; shell callers may use $'\e...' for escapes.
send_after_output = os.environ.get("PTY_SEND_AFTER_OUTPUT", "").encode("utf-8")
send_delay_ms = int(os.environ.get("PTY_SEND_DELAY_MS", "0"))
cols = int(os.environ.get("PTY_COLS", "80"))
rows = int(os.environ.get("PTY_ROWS", "24"))
resize_delay_ms = int(os.environ.get("PTY_RESIZE_DELAY_MS", "0"))
resize_cols = os.environ.get("PTY_RESIZE_COLS")
resize_rows = os.environ.get("PTY_RESIZE_ROWS")
resize_sequence_raw = os.environ.get("PTY_RESIZE_SEQUENCE", "").strip()
drain_timeout = float(os.environ.get("PTY_DRAIN_TIMEOUT_MS", "200")) / 1000.0
terminate_grace = float(os.environ.get("PTY_TERMINATE_GRACE_MS", "300")) / 1000.0
read_poll = float(os.environ.get("PTY_READ_POLL_MS", "50")) / 1000.0
read_chunk = int(os.environ.get("PTY_READ_CHUNK", "4096"))
output_delay = float(os.environ.get("PTY_OUTPUT_DELAY_MS", "0")) / 1000.0
drop_rule_raw = os.environ.get("PTY_DROP_RULE", "").strip().lower()
drop_stats_file = os.environ.get("PTY_DROP_STATS_FILE", "").strip()
capture_max_raw = os.environ.get("PTY_CAPTURE_MAX_BYTES", "")
capture_max = None
if capture_max_raw:
    try:
        capture_max = int(capture_max_raw)
        if capture_max < 0:
            capture_max = None
    except ValueError:
        print("Invalid PTY_CAPTURE_MAX_BYTES (expected integer)", file=sys.stderr)
        sys.exit(2)

drop_single_idx = None
drop_periodic = None
drop_burst_start = None
drop_burst_count = None

if drop_rule_raw:
    parts = [part.strip() for part in drop_rule_raw.split(":")]
    kind = parts[0]
    try:
        if kind == "single" and len(parts) == 2:
            drop_single_idx = int(parts[1])
            if drop_single_idx <= 0:
                drop_single_idx = None
        elif kind == "periodic" and len(parts) == 2:
            drop_periodic = int(parts[1])
            if drop_periodic <= 0:
                drop_periodic = None
        elif kind == "burst" and len(parts) == 3:
            drop_burst_start = int(parts[1])
            drop_burst_count = int(parts[2])
            if drop_burst_start <= 0 or drop_burst_count <= 0:
                drop_burst_start = None
                drop_burst_count = None
    except ValueError:
        drop_single_idx = None
        drop_periodic = None
        drop_burst_start = None
        drop_burst_count = None

send_bytes = b""
if send_file:
    try:
        with open(send_file, "rb") as handle:
            send_bytes = handle.read()
    except Exception as exc:
        print(f"Failed to read PTY_SEND_FILE: {exc}", file=sys.stderr)
        sys.exit(2)
elif raw_send:
    # unicode_escape treats str as UTF-8 bytes, corrupting literal non-ASCII.
    # raw_unicode_escape preserves code points while keeping backslash syntax.
    send_bytes = codecs.decode(raw_send.encode("raw_unicode_escape"), "unicode_escape").encode("utf-8")

send_sequence = []
if send_sequence_raw:
    try:
        if raw_send or send_file:
            raise ValueError("PTY_SEND_SEQUENCE cannot be combined with PTY_SEND or PTY_SEND_FILE")
        sequence = json.loads(send_sequence_raw)
        if not isinstance(sequence, list):
            raise ValueError("expected a JSON array")
        previous_ms = 0
        for item in sequence:
            if not isinstance(item, dict) or set(item) != {"delay_ms", "text"}:
                raise ValueError("each input must contain delay_ms and text")
            delay = item["delay_ms"]
            if type(delay) is not int or delay < previous_ms or not isinstance(item["text"], str):
                raise ValueError("delays must be nonnegative, ordered integers and text must be a string")
            previous_ms = delay
            if item["text"]:
                send_sequence.append((delay / 1000.0, item["text"].encode("utf-8")))
    except (ValueError, TypeError) as exc:
        print(f"Invalid PTY_SEND_SEQUENCE: {exc}", file=sys.stderr)
        sys.exit(2)
elif send_bytes:
    send_sequence.append((send_delay_ms / 1000.0, send_bytes))

if send_after_output and not send_sequence:
    print("PTY_SEND_AFTER_OUTPUT requires input to send", file=sys.stderr)
    sys.exit(2)

master_fd, slave_fd = pty.openpty()

try:
    import fcntl
    import struct
    import termios

    winsize = struct.pack("HHHH", rows, cols, 0, 0)
    fcntl.ioctl(slave_fd, termios.TIOCSWINSZ, winsize)
except Exception:
    pass

try:
    import fcntl

    flags = fcntl.fcntl(master_fd, fcntl.F_GETFL)
    fcntl.fcntl(master_fd, fcntl.F_SETFL, flags | os.O_NONBLOCK)
except Exception:
    pass

start = time.monotonic()
deadline = start + timeout
resize_events = []

if resize_sequence_raw:
    for raw_item in resize_sequence_raw.split(";"):
        item = raw_item.strip()
        if not item:
            continue
        try:
            delay_part, size_part = item.split(":", 1)
            cols_part, rows_part = size_part.lower().split("x", 1)
            delay_ms = int(delay_part)
            cols_val = int(cols_part)
            rows_val = int(rows_part)
            if delay_ms < 0 or cols_val <= 0 or rows_val <= 0:
                continue
            resize_events.append((start + (delay_ms / 1000.0), cols_val, rows_val))
        except ValueError:
            continue
    resize_events.sort(key=lambda event: event[0])
elif resize_delay_ms > 0 and resize_cols and resize_rows:
    try:
        resize_events.append(
            (
                start + (resize_delay_ms / 1000.0),
                int(resize_cols),
                int(resize_rows),
            )
        )
    except ValueError:
        resize_events = []

def apply_resize(target_cols: int, target_rows: int) -> None:
    try:
        import fcntl
        import struct
        import termios

        winsize = struct.pack("HHHH", target_rows, target_cols, 0, 0)
        try:
            fcntl.ioctl(master_fd, termios.TIOCSWINSZ, winsize)
        except Exception:
            pass
        if slave_fd_open is not None:
            try:
                fcntl.ioctl(slave_fd_open, termios.TIOCSWINSZ, winsize)
            except Exception:
                pass
        try:
            os.killpg(proc.pid, signal.SIGWINCH)
        except Exception:
            pass
    except Exception:
        pass

def _preexec_setup_controlling_tty() -> None:
    # `pty.openpty()` alone does not guarantee `/dev/tty` is available in the
    # child when launching as a new session. Make the slave PTY the controlling
    # terminal so terminal libraries (e.g. crossterm) can open `/dev/tty`.
    try:
        os.setsid()
    except Exception:
        pass
    try:
        import fcntl
        import termios

        fcntl.ioctl(0, termios.TIOCSCTTY, 0)
    except Exception:
        pass

child_started = time.monotonic()
child_exited = None
input_while_alive = True
proc = subprocess.Popen(
    cmd,
    stdin=slave_fd,
    stdout=slave_fd,
    stderr=slave_fd,
    close_fds=True,
    env=os.environ.copy(),
    start_new_session=False,
    preexec_fn=_preexec_setup_controlling_tty,
)
slave_fd_open = slave_fd

captured = bytearray()
send_index = 0
send_offset = 0
send_error = None
send_start = None if send_after_output else start
readiness_tail = b""
last_data = start
terminate_at = None
stop_at = None
chunk_count = 0
dropped_chunks = 0
pty_eof = False

try:
    while True:
        now = time.monotonic()
        input_due = (
            send_error is None
            and not pty_eof
            and send_start is not None
            and send_index < len(send_sequence)
            and now - send_start >= send_sequence[send_index][0]
        )
        if input_due:
            try:
                input_while_alive = input_while_alive and proc.poll() is None
                payload = send_sequence[send_index][1]
                # A nonblocking PTY write may accept only a prefix. Keep the
                # remainder and poll writability instead of dropping it.
                send_offset += os.write(master_fd, payload[send_offset:])
                if send_offset == len(payload):
                    send_index += 1
                    send_offset = 0
            except BlockingIOError:
                pass
            except OSError as exc:
                send_error = str(exc)

        while resize_events and now >= resize_events[0][0]:
            _, next_cols, next_rows = resize_events.pop(0)
            apply_resize(next_cols, next_rows)

        if terminate_at is None and now >= deadline:
            terminate_at = now + terminate_grace
            stop_at = terminate_at + drain_timeout
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except Exception:
                try:
                    proc.terminate()
                except Exception:
                    pass

        if terminate_at is not None and now >= terminate_at:
            if proc.poll() is None:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except Exception:
                    try:
                        proc.kill()
                    except Exception:
                        pass

        input_due = (
            send_error is None
            and not pty_eof
            and send_start is not None
            and send_index < len(send_sequence)
            and now - send_start >= send_sequence[send_index][0]
        )
        rlist, _, _ = select.select([] if pty_eof else [master_fd], [master_fd] if input_due else [], [], read_poll)
        if rlist:
            eof = False
            while True:
                try:
                    chunk = os.read(master_fd, read_chunk)
                except BlockingIOError:
                    break
                except OSError:
                    eof = True
                    break
                if not chunk:
                    eof = True
                    break
                if send_start is None:
                    # Match across reads independently of capture limits and
                    # deliberate output drops. Keep only a bounded suffix.
                    readiness = readiness_tail + chunk
                    if send_after_output in readiness:
                        send_start = time.monotonic()
                        readiness_tail = b""
                    else:
                        readiness_tail = readiness[-(len(send_after_output) - 1):] if len(send_after_output) > 1 else b""
                if os.environ.get("PTY_ANSWER_CPR") == "1" and b"\x1b[6n" in (bytes(captured[-3:]) + chunk):
                    import re
                    cpr_row = max(1, rows - 3)
                    m = re.findall(rb"\x1b\[1;([0-9]+)r", bytes(captured[-256:]) + chunk)
                    if m:
                        cpr_row = int(m[-1])
                    try:
                        os.write(master_fd, f"\x1b[{cpr_row};1R".encode("ascii"))
                    except Exception:
                        pass
                chunk_count += 1
                should_drop = False
                if drop_single_idx is not None and chunk_count == drop_single_idx:
                    should_drop = True
                if drop_periodic is not None and chunk_count % drop_periodic == 0:
                    should_drop = True
                if (
                    drop_burst_start is not None
                    and drop_burst_count is not None
                    and drop_burst_start <= chunk_count < (drop_burst_start + drop_burst_count)
                ):
                    should_drop = True

                if should_drop:
                    dropped_chunks += 1
                elif capture_max != 0:
                    captured.extend(chunk)
                    if capture_max is not None and capture_max > 0:
                        # Avoid O(n) tail-trimming on every read; trim lazily.
                        if len(captured) > capture_max * 2:
                            del captured[: len(captured) - capture_max]
                if output_delay > 0:
                    time.sleep(output_delay)
                last_data = now
            if eof:
                # Darwin can revoke the controlling PTY just before waitpid
                # observes its session leader's exit. Keep polling/reaping
                # under the original deadline instead of inventing exit 124.
                pty_eof = True

        exit_code = proc.poll()
        if exit_code is not None:
            if child_exited is None:
                child_exited = time.monotonic()
            if now - last_data >= drain_timeout:
                break

        if stop_at is not None and now >= stop_at and (now - last_data >= drain_timeout):
            break
finally:
    stty_file = os.environ.get("PTY_STTY_FILE", "").strip()
    if stty_file and slave_fd_open is not None:
        try:
            import termios
            attrs = termios.tcgetattr(slave_fd_open)
            lflag = attrs[3]
            icanon_str = "icanon" if (lflag & termios.ICANON) else "-icanon"
            echo_str = "echo" if (lflag & termios.ECHO) else "-echo"
            with open(stty_file, "w", encoding="utf-8") as sf:
                sf.write(f"lflag={lflag} {icanon_str} {echo_str}\n")
        except Exception as exc:
            try:
                with open(stty_file, "w", encoding="utf-8") as sf:
                    sf.write(f"error: {exc}\n")
            except Exception:
                pass
    try:
        os.close(master_fd)
    except Exception:
        pass
    if slave_fd_open is not None:
        try:
            os.close(slave_fd_open)
        except Exception:
            pass

exit_code = proc.poll()
if terminate_at is not None or exit_code is None:
    # A graceful response to our deadline signal is still a test timeout.
    exit_code = 124

if capture_max is not None and capture_max > 0 and len(captured) > capture_max:
    del captured[: len(captured) - capture_max]

with open(output_path, "wb") as handle:
    handle.write(captured)

timing_path = os.environ.get("PTY_TIMING_FILE")
if timing_path:
    # This measures the child lifecycle, excluding capture canonicalization,
    # shell metadata subprocesses and the post-exit drain interval.
    with open(timing_path, "x", encoding="utf-8") as handle:
        json.dump({
            "spawn_to_exit_ms": (child_exited - child_started) * 1000 if child_exited is not None else None,
            "timed_out": terminate_at is not None,
            "input_chunks_sent": send_index,
            "input_chunks_expected": len(send_sequence),
            "input_while_alive": input_while_alive,
        }, handle)

if send_error is not None or send_index < len(send_sequence):
    print(f"PTY input delivery incomplete: chunk={send_index}/{len(send_sequence)}, offset={send_offset}, readiness_observed={send_start is not None}, error={send_error}", file=sys.stderr)
    if exit_code == 0:
        exit_code = 1

if drop_stats_file:
    try:
        with open(drop_stats_file, "w", encoding="utf-8") as stats:
            json.dump(
                {
                    "drop_rule": drop_rule_raw,
                    "chunks_total": chunk_count,
                    "chunks_dropped": dropped_chunks,
                    "chunks_kept": max(0, chunk_count - dropped_chunks),
                },
                stats,
            )
            stats.write("\n")
    except Exception:
        pass

sys.exit(exit_code)
PY
        then
            exit_code=0
        else
            exit_code=$?
        fi
        PTY_LAST_OUTPUT="$output_file"
        PTY_LAST_EXIT="$exit_code"
        PTY_CANONICAL_FILE=""

        if [[ "$PTY_CANONICALIZE" == "1" && -f "$output_file" ]]; then
            local canonical_file="${output_file%.pty}.canonical.txt"
            if pty_canonicalize_file "$output_file" "$canonical_file" "$cols" "$rows"; then
                PTY_CANONICAL_FILE="$canonical_file"
            fi
        fi

        pty_record_metadata "$output_file" "$exit_code" "$cols" "$rows"

        if [[ "$retries" -le 1 ]]; then
            return "$exit_code"
        fi
        local size=0
        if [[ -f "$output_file" ]]; then
            size=$(wc -c < "$output_file" | tr -d ' ')
        fi
        if [[ "$exit_code" -eq 0 ]] && [[ "$size" -ge "$min_bytes" ]]; then
            return 0
        fi
        if [[ "$attempt" -ge "$retries" ]]; then
            return "$exit_code"
        fi
        local retry_delay_s
        retry_delay_s="$(awk -v ms="$retry_delay_ms" 'BEGIN {printf "%.3f", ms/1000}' || true)"
        if [[ -z "$retry_delay_s" ]]; then
            retry_delay_s="0.1"
        fi
        sleep "$retry_delay_s"
        attempt=$((attempt + 1))
    done
}
