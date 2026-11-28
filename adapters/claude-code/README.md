# Claude Code plugin packaging (EXPERIMENTAL)

Status: **untested**. Prefer `loopfix install claude-code`, which is tested.

This directory packages the same hooks as a Claude Code plugin (`hooks/hooks.json`).
It runs `loopfix hook claude-code` from `PATH`, so build and install the binary first
(`cargo install --path crates/loopfix-cli`). Do not use the plugin and the settings
install at the same time: events would be recorded twice. Duplicate deliveries are
deduplicated by event id, but interventions could still be rendered twice.
