# Contributing to Meldow

Meldow is developed and maintained by [musterkill007](https://github.com/musterkill007). Bug reports, fixes and improvements are welcome.

## Report a problem or propose a change

- Open an [issue](https://github.com/musterkill007/meldow/issues) for a bug or a feature request. Include the version and build number from the About window, the operating system of each computer and the steps to reproduce the problem.
- Report security problems privately. See the [security policy](SECURITY.md).
- Before starting a large change, open an issue to agree on the approach.

## Build and test

Use Node.js 24.14.1, npm 11.11.0, Rust 1.99.0 and CMake. You’ll also need Xcode on macOS or MSVC and the Windows SDK on Windows. Build from the repository root.

```sh
npm ci
npm run -w apps/oink build
cargo build --workspace --locked
```

See the [packaging script](build-support/package.py) and [Mac virtual microphone build instructions](apps/audio-plugin/README.md) for platform-specific builds.

Before opening a pull request, run the checks that cover your change from the repository root. On Windows, use `python` in place of `python3`.

```sh
npm run -w apps/oink typecheck
npm test -w apps/oink
cargo fmt --all --check
cargo test --workspace --locked
npm run licenses:test
python3 -m unittest discover -s packaging/tests
```

The [CI workflow](.github/workflows/ci.yml) runs these checks on macOS and Windows for every pull request.

- Add or update tests when you change behavior.
- Tests marked `#[ignore = "slow: …"]` check timing against the real clock or run a long stress load. They fail at random on a busy computer, so `cargo test` and CI leave them out. After changing the code they cover, run them on a quiet computer with `cargo test --locked -p <crate> -- --ignored <filter>`.
- Test changes to input, the clipboard, displays and audio on physical Macs and PCs where you can. Say in the pull request what you tested and on which systems.
- After adding or updating a dependency, run `npm run licenses` and commit the regenerated notices. This step needs `cargo-about` 0.9.2. New dependencies must be compatible with GPL-3.0-only.

## License of contributions

Meldow is licensed under [GPL-3.0-only](LICENSE) with [additional terms](LICENSE-ADDITIONAL-TERMS.md). By submitting a contribution, you agree to license it under the same terms. You keep the copyright in your work. Meldow has no contributor license agreement.

Submit only work that you wrote or have the right to submit. If a change includes third-party code, say where it came from and which license covers it.

## Origin and naming

Meldow is a modified version of another project. [NOTICE](NOTICE) names that project, its authors and its repository.

- Keep the attribution in `LICENSE`, `LICENSE-ADDITIONAL-TERMS.md`, `NOTICE` and the About window.
- Name the upstream project only in those legal notices and in the README paragraph that says where Meldow came from. Everywhere else, including commit messages and release notes, write "upstream". Do not use the upstream name or artwork to describe or promote Meldow.
- Internal names such as `crates/oink-*`, `apps/oink` and `OINK_*` are kept on purpose. Do not rename them in a pull request.
