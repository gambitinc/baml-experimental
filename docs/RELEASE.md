# Releasing tower + city

This document is for maintainers cutting a release of the `tower` and
`city` CLIs. End users should read the top-level `README.md` and the
`install.sh`-based install flow, not this file.

## Overview

Releases are produced by the GitHub Actions workflow at
`.github/workflows/baml-tools-release.yml`. Pushing a tag matching
`baml-tools-v*.*.*` triggers a matrix build across three platforms and
publishes a GitHub Release with tarballs attached.

```
   git tag baml-tools-v0.1.0
   git push origin baml-tools-v0.1.0
      │
      ▼
   GitHub Actions: .github/workflows/baml-tools-release.yml
      ├─ build  aarch64-apple-darwin  (macos-14)
      ├─ build  x86_64-apple-darwin   (macos-13)
      └─ build  x86_64-unknown-linux-gnu  (ubuntu-22.04)
      │
      ▼
   dist/baml-tools-v0.1.0-<target>.tar.gz  (one per platform)
      │
      ▼
   softprops/action-gh-release — creates the GitHub Release
```

Each tarball contains:

```
baml-tools-v0.1.0-<target>/
├── bin/
│   ├── tower
│   └── city
├── baml_reference.md
├── examples/
│   ├── add.py, double.py, linear.py, ...
│   └── sample_codebase/           (the full city fixture tree)
├── docs/
│   ├── TOWER.md                   (tower_of_baml/README.md)
│   ├── TOWER_ARCHITECTURE.md
│   ├── CITY.md
│   └── CITY_ARCHITECTURE.md
└── install.sh                      (for offline / local install)
```

## Cutting a release

### 1. Bump versions

Update the `version` field in both Cargo.toml files:

```
tower_of_baml/Cargo.toml   → version = "0.1.0"
city/Cargo.toml            → version = "0.1.0"
```

Keep tower and city on the same version number. They ship as a pair.

### 2. Update the changelog

If we add a `CHANGELOG.md` later, add an entry. For now, put a one-line
summary in the commit message.

### 3. Local verification

Before tagging, confirm both tools build + pass their end-to-end tests
on your local machine:

```bash
# tower, all four modes
cd tower_of_baml && cargo build --release
./target/release/tower examples/add.py          --mode arithmetic
./target/release/tower examples/sum_to.py       --mode loop \
    --pre "n >= 0" --spec "n*(n+1)/2"
./target/release/tower examples/build_url.py    --mode string
./target/release/tower examples/classify.py     --mode http

# city, sample codebase
cd ../city && cargo build --release
./target/release/city \
    ../tower_of_baml/tests/sample_codebase \
    /tmp/release_smoke -v
```

All should print `✓ verified BAML written to ...` with `attempt 1/5`.

### 4. Commit + tag + push

```bash
git commit -am "release: tower + city v0.1.0"
git tag baml-tools-v0.1.0
git push origin main baml-tools-v0.1.0
```

**Tag naming is important.** The workflow trigger is
`refs/tags/baml-tools-v*.*.*`, so a plain `v0.1.0` tag (which upstream BAML
uses) will not trigger our workflow and will not conflict with it.

### 5. Watch the CI run

The three build jobs take about 4-6 minutes each on fresh runners
(compile z3 bindings + rustpython-parser from scratch) or ~1 minute
each with a warm cache. The `release` job is near-instant.

If a build fails, common causes:

| Symptom | Fix |
|---|---|
| `z3.h: No such file or directory` on macOS | Make sure `BINDGEN_EXTRA_CLANG_ARGS` points at the homebrew z3 header path. The workflow already sets this; check if brew moved things. |
| linker errors about `-lz3` on Linux | `libz3-dev` didn't install. Retry or pin the ubuntu version. |
| rustpython-parser internal error | Upstream crate issue. Pin the version in Cargo.toml. |

After a failure, delete the tag, push a fix, re-tag:

```bash
git tag -d baml-tools-v0.1.0
git push origin :refs/tags/baml-tools-v0.1.0
# ... fix ...
git tag baml-tools-v0.1.0
git push origin baml-tools-v0.1.0
```

### 6. Verify the release

Once CI finishes, the release appears at
`github.com/<owner>/baml-experimental/releases/tag/baml-tools-v0.1.0`.

Smoke-test the install script end-to-end:

```bash
# on a fresh machine or clean shell
curl -sSf https://raw.githubusercontent.com/<owner>/baml-experimental/baml-tools-v0.1.0/install.sh \
    | TAG=baml-tools-v0.1.0 bash
tower --help
city --help
```

Then run the bundled sample codebase through city to confirm the
binaries actually execute:

```bash
city ~/.local/share/tower/examples/sample_codebase /tmp/post-install -v
```

## Prereleases

For release candidates or betas, tag with `baml-tools-v0.1.0-rc.1` or
`baml-tools-v0.1.0-beta.1`. The workflow's `prerelease` flag is auto-set
to true when the tag contains `rc` or `beta`, so it won't be marked as
"latest" in GitHub's UI.

## Runtime dependencies (users care about these)

The tarballs ship dynamically-linked binaries that depend on the
system's `libz3`. We deliberately do NOT statically link z3 because:

1. It slows the CI build significantly (~15 minutes/target).
2. `z3` updates bring optimizer improvements that users benefit from.
3. Users of BAML + claude already have a reasonable OS package
   manager available.

Static linking is still available via the z3 crate's `static-link-z3`
feature — we can opt into this in the workflow if the dep story
becomes a common support issue. Tradeoff documented here so it's an
active decision, not an oversight.

## Why not cargo-dist / crates.io / homebrew?

- **cargo-dist** is a plausible upgrade path. It auto-generates the
  workflow plus a homebrew tap and shell completions. Worth revisiting
  once the release cadence stabilizes.
- **crates.io** would require users to have both a Rust toolchain and
  `libz3-dev` installed locally. Since most tower users will be Python
  developers adopting BAML, the pre-built-binary route is friendlier.
  We can still `cargo install --git ...` for source installs.
- **Homebrew** is doable via a separate tap repo, but adds another
  moving piece. Revisit after a few releases.

## Why the tag prefix?

The upstream [BAML repo](https://github.com/BoundaryML/baml) uses bare
`v*.*.*` tags for its own releases. Our `baml-tools-v*.*.*` prefix ensures:

1. Our workflow only fires for baml-tools releases.
2. Pulling upstream tags doesn't accidentally re-trigger our build.
3. Users can see at a glance which tags are which tool.

If we later split tower/city into their own repo, the prefix can be
dropped and plain `v*.*.*` resumed.
