#!/usr/bin/env bash
# Model-checks the TLA+ specifications under spec/tla with TLC.
#
#   bash scripts/run-tla-check.sh                  # every model, every check
#   bash scripts/run-tla-check.sh CellEvacuation   # only the named model(s)
#
# <Model>.cfg must pass: no invariant, property or deadlock error.
# <Model>_Buggy_<Rule>.cfg switches one protocol rule off and must make TLC
# report exactly the violation named in its "\* EXPECT:" line, with a
# counterexample trace. A mutation TLC does not catch fails the run.
# Mutants run on one worker, so a safety counterexample is the shortest one
# and the same every time; a liveness counterexample may vary in length.
#
# Environment:
#   JAVA            java binary (default: java on PATH, 11 or newer)
#   TLA_CACHE_DIR   where tla2tools.jar is cached (default: $TMPDIR/fast-relay-tla)
#   TLA_WORKERS     TLC worker threads for the passing models (default: auto)
#   TLA_LOG_DIR     keep the full TLC output of every run in this directory
set -euo pipefail

TLA_VERSION="1.8.0"
TLA_SHA256="31fe0a81bb10c68f42b1a3fbfb9b3134122e866bfe6191869291b4d41a55191c"
TLA_URL="https://github.com/tlaplus/tlaplus/releases/download/v${TLA_VERSION}/tla2tools.jar"

ROOT="$(CDPATH="" cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." >/dev/null && pwd)"
SPEC_DIR="$ROOT/spec/tla"
CACHE_DIR="${TLA_CACHE_DIR:-${TMPDIR:-/tmp}/fast-relay-tla}"
JAR="$CACHE_DIR/tla2tools-${TLA_VERSION}.jar"
JAVA_BIN="${JAVA:-java}"
WORKERS="${TLA_WORKERS:-auto}"

die() {
    printf 'run-tla-check: %s\n' "$1" >&2
    exit 2
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

fetch_tools() {
    if [ -f "$JAR" ] && [ "$(sha256_of "$JAR")" = "$TLA_SHA256" ]; then
        return
    fi
    mkdir -p "$CACHE_DIR"
    local part="$JAR.part.$$"
    printf 'Downloading tla2tools.jar v%s\n' "$TLA_VERSION"
    curl -fsSL --retry 3 --retry-delay 2 -o "$part" "$TLA_URL" || die "could not download $TLA_URL"
    local actual
    actual="$(sha256_of "$part")"
    if [ "$actual" != "$TLA_SHA256" ]; then
        rm -f "$part"
        die "tla2tools.jar checksum mismatch: expected $TLA_SHA256, got $actual"
    fi
    mv "$part" "$JAR"
}

# Prints the value TLC reported on its last progress line, or "-".
stat_of() {
    local value
    value="$(sed -n "$2" "$1" | tail -n 1)"
    printf '%s' "${value:--}"
}

run_tlc() {
    local cfg="$1" log="$2" meta="$3" workers="$4"
    (
        CDPATH="" cd -- "$SPEC_DIR" >/dev/null
        "$JAVA_BIN" -XX:+UseParallelGC -cp "$JAR" tlc2.TLC \
            -config "$cfg.cfg" -workers "$workers" -metadir "$meta" -noGenerateSpecTE \
            "${cfg%%_Buggy_*}" >"$log" 2>&1
    )
}

command -v "$JAVA_BIN" >/dev/null 2>&1 || die "java not found (set JAVA)"
[ -d "$SPEC_DIR" ] || die "missing $SPEC_DIR"
fetch_tools

WORK="$(mktemp -d "${TMPDIR:-/tmp}/fast-relay-tlc.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
LOG_DIR="${TLA_LOG_DIR:-$WORK/logs}"
mkdir -p "$LOG_DIR"

failures=0
rows=""
ran=0

record() {
    rows="${rows}$1"$'\n'
}

fail() {
    failures=$((failures + 1))
    printf '  FAIL: %s\n' "$1"
    sed 's/^/    | /' "$2" | tail -n 60
}

for cfg_path in "$SPEC_DIR"/*.cfg; do
    [ -e "$cfg_path" ] || die "no .cfg files in $SPEC_DIR"
    cfg="$(basename "$cfg_path" .cfg)"
    model="${cfg%%_Buggy_*}"
    if [ "$#" -gt 0 ]; then
        wanted=0
        for name in "$@"; do
            [ "$name" = "$model" ] && wanted=1
        done
        [ "$wanted" -eq 1 ] || continue
    fi
    [ -f "$SPEC_DIR/$model.tla" ] || die "$cfg.cfg has no $model.tla"
    ran=$((ran + 1))

    log="$LOG_DIR/$cfg.log"
    started="$(date +%s)"
    status=0
    if [ "$cfg" = "$model" ]; then workers="$WORKERS"; else workers=1; fi
    run_tlc "$cfg" "$log" "$WORK/meta-$cfg" "$workers" || status=$?
    seconds=$(( $(date +%s) - started ))
    distinct="$(stat_of "$log" 's/.* \([0-9][0-9]*\) distinct states found.*/\1/p')"
    depth="$(stat_of "$log" 's/^The depth of the complete state graph search is \([0-9][0-9]*\).*/\1/p')"

    if [ "$cfg" = "$model" ]; then
        printf '[verify ] %-46s ' "$cfg"
        if [ "$status" -eq 0 ] && grep -q '^Model checking completed. No error has been found.' "$log"; then
            printf 'OK    %9s distinct states, depth %s, %ss\n' "$distinct" "$depth" "$seconds"
            record "| \`$cfg\` | pass | $distinct | $depth | all invariants and properties hold | ${seconds}s |"
        else
            printf 'ERROR (TLC exit %s)\n' "$status"
            fail "$cfg must model-check cleanly" "$log"
            record "| \`$cfg\` | **FAILED** | $distinct | $depth | TLC exit $status | ${seconds}s |"
        fi
        continue
    fi

    # Negative check: "\* EXPECT: <invariant|action|temporal> <Name>".
    expect="$(sed -n 's/^\\\* EXPECT: *//p' "$cfg_path" | head -n 1)"
    kind="${expect%% *}"
    name="${expect#* }"
    case "$kind" in
        invariant) message="Error: Invariant $name is violated."; want_status=12 ;;
        action) message="Error: Action property $name is violated."; want_status=13 ;;
        temporal) message="Error: Temporal property $name was violated."; want_status=13 ;;
        *) die "$cfg.cfg needs a '\\* EXPECT: <invariant|action|temporal> <Name>' line" ;;
    esac
    trace_states="$(grep -c '^State [0-9][0-9]*: ' "$log" || true)"

    printf '[mutant ] %-46s ' "$cfg"
    if [ "$status" -eq "$want_status" ] && grep -Fq "$message" "$log" && [ "$trace_states" -ge 2 ]; then
        printf 'CAUGHT %s %s, %s-state counterexample, %ss\n' "$kind" "$name" "$trace_states" "$seconds"
        record "| \`$cfg\` | caught | $distinct | $trace_states-state trace | $kind \`$name\` violated | ${seconds}s |"
    else
        printf 'NOT CAUGHT (TLC exit %s)\n' "$status"
        fail "$cfg must violate $kind $name with a counterexample" "$log"
        record "| \`$cfg\` | **NOT CAUGHT** | $distinct | - | expected $kind \`$name\` | ${seconds}s |"
    fi
done

[ "$ran" -gt 0 ] || die "no configuration matched: $*"

summary="| Configuration | Result | Distinct states | Depth / trace | Outcome | Time |
|---|---|---|---|---|---|
${rows}"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    printf '## TLC model checking\n\n%s\n' "$summary" >>"$GITHUB_STEP_SUMMARY"
fi

if [ "$failures" -gt 0 ]; then
    printf '\nTLA+ check: FAIL (%s of %s runs)\n' "$failures" "$ran"
    exit 1
fi
printf '\nTLA+ check: PASS (%s runs)\n' "$ran"
