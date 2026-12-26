# Contributing to Caelum

Bug reports, fixes and improvements to Anemo, Vireo and the code they share
are welcome.

## Reporting a bug

Open an [issue](https://github.com/caelum-im/caelum/issues) that says which app
and version it is, on which platform, what you did, what happened and what you
expected. Look through the known limitations first: those of
[both apps](README.md#known-limitations), and those in the README of
[Anemo](apps/anemo/README.md) or [Vireo](apps/vireo/README.md). Leave
passwords, tokens, keys and private messages out of logs and screenshots.

## Making a change

For anything large, open an issue first, so that we can agree on it before you
put work into it.

The README says how to [build the apps](README.md#building), how the
[project is laid out](README.md#project-layout) and how to
[run the checks and tests](README.md#development). Besides those:

- Keep each protocol in its own app's code. Shared crates name neither app;
  they ask `caelum_core::app()`.
- Add or update tests for what you change where you can, and the README where
  it describes it.
- After changing dependencies, `Cargo.lock` included, run `scripts/licenses.py`
  to update the licenses the apps show.
- Change vendored crates as described under
  [Vendored crates](README.md#vendored-crates).

Before you open a pull request, run at least:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Keep a pull request to one subject, and say in it what you tested and on which
platforms. Commit messages follow
[Conventional Commits](https://www.conventionalcommits.org/), such as
`fix(xmpp): keep the order of messages after reconnecting`.

## License of contributions

Caelum is licensed under the
[GNU Affero General Public License v3.0 or later](LICENSE), with the
[App Store Distribution Exception](LICENSE-EXCEPTION.md) as an additional
permission. The exception covers only material whose copyright holders have
granted it, so every contribution has to come with it.

By submitting a contribution, you agree to license it under the AGPL, version 3
or later, and grant the additional permission in `LICENSE-EXCEPTION.md` for it.
You also confirm that you have the right to do so, because you wrote it or
because its copyright holders allow it. You keep the copyright to your work.

Say so in the pull request if it contains code or other material by someone
else, with its source and license. Changes to vendored third-party code, such
as the crates in `patches/`, are also licensed under that code's own license.

Start new Rust, Java, Python and shell files with this header, in the comment style
of the language:

```rust
// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
```
