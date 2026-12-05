## What

<!-- What the change does, in a sentence or two. -->

## How

<!-- How it does it. Name the files or functions to read first. -->

## Why

<!-- The problem it fixes, or what it makes possible. -->

## Testing and evidence

<!-- What you ran and what happened: cargo tests, a transfer to a real Kindle, screenshots from `cargo run --features fake-ui`, before/after file sizes, or log lines. -->

## Risk

<!-- What could break, and on which OS, Kindle model, or input format. If you write "none", say why. -->

## Checklist

- [ ] `cargo test --locked` and `cargo test --locked --features fake-ui` pass with zero warnings
- [ ] Tested on a real Kindle or via `cargo run --features fake-ui`, or explained under Testing and evidence why not applicable
- [ ] I've read every line of this diff and can explain it
- [ ] The change does one thing: no unrelated edits, reformatting, or drive-by renames
- [ ] I understand this may be closed without review, and that there is no timeline for a merge
