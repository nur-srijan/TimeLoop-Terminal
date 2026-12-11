# Repository Agent Guidelines

When making changes to this repository from a cloud/remote VM:

1. Verify changes with `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, and `cargo test --all-features`.
2. Do not leave verified work uncommitted on the VM: create a new feature branch, commit the changes, push to `origin`, and open a Pull Request (unless the user explicitly asks to push directly to `main` or an existing branch).
3. Share the branch name and PR link with the user for diff review.
