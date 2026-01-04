# cargo-wadd

A crude workaround for `cargo add --workspace` until [rust-lang/cargo#10608](https://github.com/rust-lang/cargo/issues/10608) lands (discussed since 2022).

Adds dependencies to `[workspace.dependencies]` by temporarily running `cargo add` on a member package, diffing the result, and appending new entries to the workspace root.

## Install

```bash
cargo install --git https://github.com/mishamsk/cargo-workspace-add
```

## Usage

```bash
cargo wadd serde
cargo wadd tokio -F full
cargo wadd serde tokio rand
```

`--dev` is ignored (workspace has no dev-deps).

## Warning

This is a personal helper, very crude implementation. Use at your own risk.

## License

MIT
