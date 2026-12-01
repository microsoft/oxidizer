# Cargo Anvil follow-up

Remove the `workspace.metadata.unused-deps.allowed` list after
cargo-unused-deps stops reporting uninherited workspace-member catalog entries.
The catalog keeps path entries for workspace members available even when no
current member uses them. Track the upstream fix in microsoft/ox-tools#402 and
remove this local allowlist after that fix is released and adopted.
