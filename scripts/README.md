# Developer scripts

## Windows: nextest with a clean environment

```powershell
cargo install cargo-nextest --locked
scripts\nextest.bat            # whole suite
scripts\nextest.bat unit       # codeness binary unit tests (serial groups apply)
scripts\nextest.bat clean      # remove target\fast100-tui and %TEMP%\fast100-tui-*
```

`nextest.bat` clears the same host-injected `CLAUDE_*`/`ANTHROPIC_*`/`CODENESS_*`/`OPENAI_*`/`DOGE_*` variables as CI, removes ConPTY capture scratch, and then runs `cargo nextest run --locked --all-features`. Groups, slow-timeouts, and the no-retry policy live in `.config/nextest.toml`; the wrapper never retries a failed test.

Nextest overrides match the full Rust test path, so verify a filter after editing the config. Each command below should list the named test and no other test; no test output means the filter does not match:

```powershell
cargo nextest list --locked --all-features -E "binary(codeness) and test(=commands::tests::status_text_delegates_to_its_own_cwd_lookup)"
cargo nextest list --locked --all-features -E "binary(codeness) and test(=tools::shell_tools::tests::background_command_survives_the_call_and_its_output_file_grows)"
```

## Windows: serial cargo groups

```powershell
scripts\test.bat serial-groups
```

`scripts\serial-groups.txt` is the shared list used by local runs and CI. `scripts\test.bat serial-groups` clears the same host-injected provider variables as CI, then runs each filter with `--test-threads=1`. `scripts\check-serial-groups.ps1` validates the list against the binary's test inventory and fails if a filter matches zero tests.

## Windows: npm package payload

Node 24+ is required. The package ships only `bin\codeness.cjs` and the native `target\release\codeness.exe`; the whole Cargo target tree is not included.

```powershell
node scripts\prepare-package.cjs               # build release and verify the packaged layout
node scripts\prepare-package.cjs --verify-only # verify an already built layout
node --test tests\package_launcher.test.cjs    # launcher-only Node tests
```

`prepare-package.cjs` reads Cargo metadata, so it honors `CARGO_TARGET_DIR` and a target directory configured through Cargo. It copies the built binary into the fixed package layout and compares the launcher with the native executable for `--version`, `--help`, and an invalid option. `npm pack` and `npm publish` run it through `prepack`.

## Windows: fast100 TUI golden frames

Requires Windows (ConPTY), Python 3.8+, and a built `codeness.exe`. The wrapper clears host-injected provider variables, then resolves the binary from the explicit argument, `target\release\codeness.exe`, or `target\debug\codeness.exe`, in that order.

```powershell
cargo build --locked --release --bin codeness
scripts\tui_snapshots.bat check                                  # capture and compare, goldens untouched
scripts\tui_snapshots.bat generate target\release\codeness.exe    # recapture and overwrite the goldens
scripts\tui_snapshots.bat check target\release\codeness.exe --screen model --cols 80
```

The goldens are `tests\golden\fast100\tui_<screen>_<cols>x<rows>.txt` for `main`, `model`, and `config` at 80x24 and 120x30, plus `tui_snapshots.json`. `check` runs `tests\fast100_tui_snapshots.py --check` and compares only the visible grid after the `---` header separator; the header's binary path, exit status (`124` is the expected deadline kill), and byte counts are ignored. A mismatch or missing golden prints a unified diff and exits 1, leaving the fresh capture in `target\fast100-tui\actual\`. Exit 2 means the binary or arguments are invalid. `generate` overwrites the frames and manifest without comparing them, so review the diff before committing; never hand-edit a frame. Captures use a real Windows ConPTY and run serially, so do not run two capture jobs at once.

## Performance benchmarking scripts

### `run-benchmarks.sh`
Runs complete benchmark suite:
- Compilation time (clean, incremental, module change)
- Runtime performance (Criterion benchmarks)
- Command response times (hyperfine)
- Binary size analysis (cargo-bloat)

```bash
./scripts/run-benchmarks.sh
```

Results saved to `results/` directory.

### `record-baseline.sh`
Records benchmark results as baseline data:
- Extracts metrics from result files
- Updates `baseline_data/*.txt` files
- Ready for git commit

```bash
./scripts/record-baseline.sh
```

### `profile-memory.sh`
Monitors memory usage over time:
- Tracks RSS memory usage
- Samples every 5 seconds
- Useful for leak detection

```bash
./scripts/profile-memory.sh
```

## Requirements

Install tools:
```bash
cargo install hyperfine cargo-bloat criterion
```

## CI Integration

See `.github/workflows/benchmarks.yml` for automated benchmark runs on:
- Pull requests (compare against main)
- Main branch (update baselines)
- Nightly (regression detection)
