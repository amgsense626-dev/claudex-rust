# CI/CD Pipeline Documentation

**Version**: 1.0.0  
**Last Updated**: 2026-11-29

## Overview

Claudex uses a comprehensive CI/CD pipeline with multiple quality gates to ensure code quality, security, and performance before merging changes.

## Pipeline Architecture

```
Pull Request → CI → Security → Quality → Benchmarks → Merge
                ↓
            (all pass)
                ↓
          Merge to main
                ↓
          Tag: vX.Y.Z
                ↓
          Release Build
                ↓
      GitHub Release Created
```

## Workflows

### 1. CI Workflow (`.github/workflows/ci.yml`)

**Triggers**: Pull requests, pushes to main

**Jobs**:
- **Test Suite**: Runs unit and integration tests on Windows
- **Coverage**: Generates Windows line coverage with cargo-llvm-cov; less than 70% fails CI
- **Documentation**: Builds all enabled targets' documentation on Windows. The current binary has no library doctest target; `cargo test --all-features` automatically runs eligible library doctests if one is added.
- **Integration Tests**: Runs full integration test suite

**Quality Gates**:
- ✅ All tests must pass (100%)
- ✅ Code must compile without warnings
- ✅ Total line coverage must be at least 70%
- ✅ Documentation must build without warnings
- ✅ Integration tests must pass

**Artifacts**:
- Windows release executable (`claudex.exe`)
- Integration test log
- Coverage reports

**Timeout**: 30 minutes

### 2. Security Workflow (`.github/workflows/security.yml`)

**Triggers**: Pull requests, pushes to main, weekly schedule

**Jobs**:
- **cargo-audit**: Checks for known vulnerabilities
- **cargo-deny**: Enforces dependency policies
- **Clippy Security**: Security-focused lints
- **Crate Audit**: Checks for banned APIs and patterns

**Quality Gates**:
- ✅ No high/critical vulnerabilities
- ✅ All dependencies meet license policy
- ✅ No banned dependencies
- ✅ Security clippy lints pass

**Schedule**: Weekly on Sunday at midnight UTC

### 3. Quality Workflow (`.github/workflows/quality.yml`)

**Triggers**: Pull requests, pushes to main

**Jobs**:
- **rustfmt**: Code formatting check
- **Clippy Pedantic**: Comprehensive linting
- **Code Metrics**: LOC analysis with tokei
- **Complexity**: Cyclomatic complexity analysis
- **Coverage**: Detailed coverage with HTML reports

**Quality Gates**:
- ✅ Code must be formatted (`cargo fmt`)
- ✅ No clippy warnings (pedantic level)
- ✅ Coverage ≥ 70% (target: 80%)
- The enforced minimum is absolute line coverage; this workflow does not compare the result with a baseline.

**Artifacts**:
- HTML coverage reports
- Code metrics (JSON)
- Complexity analysis

### 4. Performance Benchmarks (`.github/workflows/benchmarks.yml`)

**Triggers**: Pull requests, pushes to main, nightly schedule

**Jobs**:
- **Criterion Benchmarks**: 7 benchmark suites
- **Compilation Benchmarks**: Clean and incremental builds
- **Binary Size Analysis**: cargo-bloat reports
- **Command Benchmarks**: CLI performance
- **Regression Detection**: Automated comparison

**Quality Gates**:
- ⚠️  No benchmark > 10% slower than baseline
- ⚠️  Binary size increase < 5%
- ℹ️  Compilation time tracked

**Features**:
- PR comments with performance comparison
- Historical tracking
- Automated regression detection

**Schedule**: Nightly at 2 AM UTC

### 5. Release Workflow (`.github/workflows/release.yml`)

**Triggers**: Git tag push (`v*.*.*`), manual dispatch

**Jobs**:
- **Verify**: Validates version format and Cargo.toml match
- **Build**: Builds and smoke-tests `claudex.exe` for `x86_64-pc-windows-msvc` and creates its checksum
- **Package**: Downloads the Windows artifact, verifies the checksum, and publishes both files
- **Notify**: Posts release notification

**Artifacts**:
- `claudex-X.Y.Z-windows-x64.exe`
- `claudex-X.Y.Z-windows-x64.exe.sha256` (verify the downloaded pair with `sha256sum --check`)

**Version Format**: vMAJOR.MINOR.PATCH (e.g., v0.3.0)

### 6. Dependency Management (`.github/dependabot.yml`)

**Automated Updates**:
- **Weekly**: Grouped minor/patch updates
- **Daily**: Security updates only
- **GitHub Actions**: Weekly updates

**Configuration**:
- Max 10 PRs for regular updates
- Max 5 PRs for security updates
- Auto-label: `dependencies`, `security`

## Quality Gate Matrix

| Gate | Trigger | Blocking | Threshold | Workflow |
|------|---------|----------|-----------|----------|
| Compilation | PR/Push | ✅ Yes | Must succeed | CI |
| Tests | PR/Push | ✅ Yes | 100% pass | CI |
| Security Audit | PR/Push | ✅ Yes | No high/critical | Security |
| Clippy | PR/Push | ✅ Yes | No warnings | Quality |
| Format | PR | ✅ Yes | No diffs | Quality |
| Line coverage | PR/Push | ✅ Yes | ≥70% | CI, Quality |
| Coverage regression | PR | Not measured | <5% drop (goal) | — |
| Performance | PR | ⚠️ Warn | <10% slower | Benchmarks |
| Binary Size | PR | ℹ️ Info | <5% larger | Benchmarks |

## Release Process

### Manual Release

1. **Update version** in `Cargo.toml`:
   ```toml
   [package]
   version = "0.3.0"
   ```

2. **Update CHANGELOG.md**:
   ```markdown
   ## [0.3.0] - 2026-11-29
   ### Added
   - New feature X
   ### Fixed
   - Bug Y
   ```

3. **Commit changes**:
   ```bash
   git add Cargo.toml CHANGELOG.md
   git commit -m "chore: bump version to 0.3.0"
   ```

4. **Create and push tag**:
   ```bash
   git tag v0.3.0
   git push origin main
   git push origin v0.3.0
   ```

5. **Monitor release workflow**:
   - Check GitHub Actions tab
   - Release appears at: https://github.com/claudex/claudex/releases

### Automated Release (via workflow_dispatch)

1. Go to Actions → Release workflow
2. Click "Run workflow"
3. Enter version (e.g., `v0.3.0`)
4. Click "Run workflow"

### Semantic Versioning

- **MAJOR** (X.0.0): Breaking API changes
- **MINOR** (0.X.0): New features, backward compatible
- **PATCH** (0.0.X): Bug fixes, backward compatible

## Branch Protection Rules

Recommended GitHub branch protection for `main`:

```yaml
Require:
  - Pull request reviews (1+)
  - Status checks to pass before merging:
    - Test Suite (windows-latest)
    - Status Check
    - Code Coverage
    - Quality Gate Summary
    - Dependency Vulnerabilities
    - Dependency Policies
    - Code Formatting
    - Clippy Pedantic Lints
  - Branches to be up to date before merging
  
Restrictions:
  - Restrict who can push to matching branches
  - Require linear history
  - Do not allow force pushes
  - Do not allow deletions
```

## Local Development

### Pre-commit Checks

Run these before pushing:

```bash
# Format code
cargo fmt

# Check compilation
cargo check --all-features

# Run clippy
cargo clippy --all-features -- -D warnings

# Run tests
cargo test --all-features

# Check security
cargo audit
cargo deny check
```

### Running Benchmarks Locally

```bash
# Run all benchmarks
cargo bench

# Run specific benchmark
cargo bench --bench api_calls

# Save baseline
cargo bench -- --save-baseline my-baseline

# Compare against baseline
cargo bench -- --baseline my-baseline
```

### Coverage Reports Locally

```bash
# Install cargo-llvm-cov
cargo install cargo-llvm-cov

# Generate HTML report in a known directory, independent of Cargo's target directory
cargo llvm-cov --workspace --all-features --html --output-dir coverage-report

# Check the same profiles against the CI minimum
cargo llvm-cov report --fail-under-lines 70

# Open report on Windows (PowerShell)
start coverage-report/html/index.html
```

## Troubleshooting

### CI Failing on Compilation

**Symptoms**: Build fails with compilation errors

**Solutions**:
1. Run `cargo check` locally to reproduce
2. Check that all dependencies in `Cargo.lock` are up to date
3. Verify Rust version matches CI (see workflow file)
4. Check for platform-specific code issues (Windows vs Unix)

### Tests Passing Locally but Failing in CI

**Common Causes**:
- Race conditions in concurrent tests
- Hardcoded file paths (use `tempfile` crate)
- Timing assumptions (network requests, file I/O)
- Platform-specific behavior

**Solutions**:
1. Run tests with `cargo test -- --test-threads=1` to detect races
2. Use absolute paths or `std::env::current_dir()`
3. Add timeouts and retries for flaky tests
4. Reproduce on Windows x64 with the MSVC toolchain used by CI

### Coverage Below Threshold

**Symptoms**: The `Check line coverage threshold` step exits nonzero when total line coverage is below 70%.

**Solutions**:
1. Run coverage locally: `cargo llvm-cov --html`
2. Identify uncovered lines in HTML report
3. Add tests for uncovered code paths
4. Consider if code is reachable (dead code elimination)

### Performance Regression Detected

**Symptoms**: Benchmark job reports regressions

**Solutions**:
1. Review the regression report in PR comments
2. Run benchmarks locally to reproduce
3. Use profiling tools (`cargo flamegraph`, `perf`)
4. Consider if regression is acceptable for the feature
5. Optimize hot paths identified by profiler

### Security Audit Failure

**Symptoms**: cargo-audit reports vulnerabilities

**Solutions**:
1. Review advisory details: https://rustsec.org/
2. Update affected dependencies: `cargo update <crate>`
3. If no fix available:
   - Find alternative crate
   - Audit usage to confirm impact
   - Add temporary exception in `deny.toml` with justification

### Dependabot PRs Not Merging

**Common Issues**:
- CI failures due to breaking changes
- Merge conflicts with other PRs
- Multiple related updates need to be grouped

**Solutions**:
1. Review Dependabot PR CI failures
2. Rebase: `@dependabot rebase`
3. Recreate: `@dependabot recreate`
4. Close and manually update if needed

## Performance Optimization

### Workflow Caching

All workflows use cargo caching to speed up builds:

```yaml
- uses: actions/cache@v4
  with:
    path: |
      ~/.cargo/registry
      ~/.cargo/git
      target
    key: ${{ runner.os }}-cargo-${{ hashFiles('**/Cargo.lock') }}
```

**Cache Invalidation**: Automatic when `Cargo.lock` changes

### Parallelization

- The Windows test suite, coverage, and documentation jobs run independently.
- The integration job waits for the test suite. Host-independent reporting jobs can use Linux.

### Timeout Configuration

- CI: 30 minutes
- Security: 15 minutes
- Quality: 20 minutes
- Benchmarks: 30 minutes (nightly only)
- Release: 30 minutes for the Windows build

## Monitoring and Metrics

### GitHub Actions Insights

View workflow performance:
1. Go to Actions tab
2. Click workflow name
3. Click "⋯" → "View workflow runs"
4. Analyze trends in run times and failure rates

### Coverage Trends

Track coverage over time:
1. View coverage badges in README
2. Download coverage artifacts from workflow runs
3. Use Codecov dashboard (if integrated)

### Performance Baselines

Benchmark results stored as artifacts:
- Download from Actions → Benchmarks → Artifacts
- Compare across commits for trend analysis
- Nightly runs provide historical baselines

## Security Best Practices

### Secrets Management

**Never commit**:
- API keys
- Passwords
- Private keys
- OAuth tokens

**Use GitHub Secrets** for sensitive data:
1. Settings → Secrets and variables → Actions
2. Add secret
3. Reference in workflow: `${{ secrets.SECRET_NAME }}`

### Dependency Auditing

**Weekly Security Scans**:
- cargo-audit checks for known vulnerabilities
- cargo-deny enforces license compliance
- Dependabot creates security update PRs

**Manual Checks**:
```bash
# Check for vulnerabilities
cargo audit

# Check dependency tree
cargo tree

# Audit specific crate
cargo audit --deny <RUSTSEC-ID>
```

## Continuous Improvement

### Adding New Benchmarks

1. Create benchmark file in `benches/`
2. Add to `Cargo.toml`:
   ```toml
   [[bench]]
   name = "my_benchmark"
   harness = false
   ```
3. Update `.github/workflows/benchmarks.yml` to include new benchmark

### Adding New Quality Gates

1. Create new job in appropriate workflow
2. Update quality gate matrix in this document
3. Consider impact on PR feedback time
4. Add to branch protection rules

### Updating Thresholds

**Line Coverage Threshold** (`.github/workflows/ci.yml` and `.github/workflows/quality.yml`): after generating coverage, both jobs enforce the same minimum without rerunning tests.
```bash
cargo llvm-cov report --fail-under-lines 70
```

**Regression Threshold** (`.github/workflows/benchmarks.yml`):
```bash
python scripts/check_regression.py main pr 10  # 10% threshold
```

## Support

**Issues**: https://github.com/claudex/claudex/issues  
**Discussions**: https://github.com/claudex/claudex/discussions  
**Security**: See SECURITY.md for responsible disclosure

## References

- [GitHub Actions Documentation](https://docs.github.com/en/actions)
- [Cargo Book](https://doc.rust-lang.org/cargo/)
- [Criterion.rs Guide](https://bheisler.github.io/criterion.rs/book/)
- [cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov)
- [cargo-deny](https://embarkstudios.github.io/cargo-deny/)
