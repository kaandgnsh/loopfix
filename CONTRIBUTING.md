# Contributing

1. `cargo fmt --all && cargo clippy --all-targets -- -D warnings && cargo test --all`
2. Detector changes need a fixture: add a scenario to `scripts/gen_fixtures.py`,
   regenerate (`python3 scripts/gen_fixtures.py`), and label it in the generator.
   Every new loop detector needs at least one **legitimate** look-alike trace that must stay clean.
3. Run `cargo run -p loopfix-cli -- benchmark`. PRs must not flag any legitimate fixture.
4. Never claim a capability in docs that is not covered by a test, and label it
   EXPERIMENTAL or PLANNED otherwise. Real traces must be redacted and consented.
5. Keep dependencies minimal; justify any new crate in the PR.
