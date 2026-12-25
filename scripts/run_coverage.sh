#!/usr/bin/env bash
set -euo pipefail

source ~/.cargo/env
REPO_ROOT="/home/fengshoubo/harbor_rust"
cd "$REPO_ROOT"

SYSROOT=$(rustc --print sysroot)
LLVM_BIN="$SYSROOT/lib/rustlib/x86_64-unknown-linux-gnu/bin"
LLVM_PROFDATA="$LLVM_BIN/llvm-profdata"
LLVM_COV="$LLVM_BIN/llvm-cov"

COV_DIR="$REPO_ROOT/target/llvm-cov"
OUT_DIR="$REPO_ROOT/benchmarks/results"
mkdir -p "$COV_DIR" "$OUT_DIR"
rm -f "$COV_DIR"/*.profraw "$COV_DIR"/merged.profdata

export RUSTFLAGS="-C instrument-coverage"
export LLVM_PROFILE_FILE="$COV_DIR/harbor-%p-%m.profraw"

echo "Running workspace tests with LLVM source-based coverage..."
cargo test --workspace --exclude harbor-py --no-fail-fast

echo "Merging .profraw profiles..."
"$LLVM_PROFDATA" merge -sparse "$COV_DIR"/*.profraw -o "$COV_DIR/merged.profdata"

# Collect unique instrumented test binaries + harbor CLI binary (supports both deps/ and build/*/out/ layouts)
OBJECTS=()
while IFS= read -r bin; do
    OBJECTS+=("-object" "$bin")
done < <(
    find "$REPO_ROOT/target/debug/deps" "$REPO_ROOT/target/debug/build" \
        -type f -executable \
        ! -name "*.so" ! -name "*.rlib" ! -name "*.d" ! -name "build-script-*" ! -name "build_script_*" \
        -path "*/out/*" \
        2>/dev/null \
    | grep -E '/(harbor[_-]|agent_tests|core_tests|lint_tests|orchestrator_tests|runtime_tests|server_tests|verifier_tests|cli_tests)' \
    | sort -u
)
while IFS= read -r bin; do
    OBJECTS+=("-object" "$bin")
done < <(
    find "$REPO_ROOT/target/debug/deps" -maxdepth 1 -type f -executable \
        ! -name "*.so" ! -name "*.rlib" ! -name "*.d" \
        \( -name "harbor_*" -o -name "harbor-*" -o -name "*_tests-*" -o -name "harbor" \) \
        2>/dev/null \
    | sort -u
)
if [[ -x "$REPO_ROOT/target/debug/harbor" ]]; then
    OBJECTS+=("-object" "$REPO_ROOT/target/debug/harbor")
fi
echo "Collected ${#OBJECTS[@]} object args for llvm-cov"

IGNORE_RE='(/\.cargo/|/\.rustup/|/tests/|/rustc/)'

echo "Generating LLVM coverage report..."
"$LLVM_COV" report \
    --instr-profile="$COV_DIR/merged.profdata" \
    --ignore-filename-regex="$IGNORE_RE" \
    "${OBJECTS[@]}" \
    > "$OUT_DIR/rust_coverage_report.txt"

"$LLVM_COV" export \
    --summary-only \
    --instr-profile="$COV_DIR/merged.profdata" \
    --ignore-filename-regex="$IGNORE_RE" \
    "${OBJECTS[@]}" \
    > "$OUT_DIR/rust_coverage_summary.json"

cat "$OUT_DIR/rust_coverage_report.txt"
