# baml-experimental

A **fork of [BAML](https://github.com/BoundaryML/baml)** — an open-source
typed language for building reliable LLM workflows and agents. This
repository tracks the upstream project and layers on four experimental
capabilities.

> Read about upstream BAML first: [docs.boundaryml.com](https://docs.boundaryml.com)
> and the main repo at [github.com/BoundaryML/baml](https://github.com/BoundaryML/baml).

Everything upstream still works exactly as documented — this fork is
strictly additive. The experimental features live alongside the
standard BAML workspace.

---

## What this fork adds

### 1. Tower of BAML — nondeterministic verifiable transpilation
`./tower_of_baml/` — a CLI that transpiles a Python function into BAML
and then uses **Z3** to prove the two are equivalent for every possible
input. It generates candidate BAML with `claude -p` and rejects any
candidate that isn't formally verified by an SMT solver.

Four verification modes:
- **arithmetic** — integer functions, Z3 integer theory
- **loop** — `while` loops with LLM-generated loop invariants and
  Hoare-triple discharge
- **string** — string-concatenation functions, Z3 string theory
- **http** — OpenAI-style chat-completion calls via `http.client`,
  verified by rendering both sides with a sentinel and proving
  byte-identity of the outgoing HTTP request via Z3 string theory

Based on the LLMLift methodology (Bhatia et al., NeurIPS 2024,
[arXiv:2406.03003](https://arxiv.org/abs/2406.03003)). One verified
candidate usually lands on the first LLM attempt; the Z3 `unsat` result
is a proof of equivalence over all inputs, not a batch of passing
tests.

```bash
cd tower_of_baml && cargo build --release
./target/release/tower examples/add.py --mode arithmetic
./target/release/tower examples/sum_to.py --mode loop \
    --pre "n >= 0" --spec "n*(n+1)/2"
./target/release/tower examples/build_url.py --mode string
./target/release/tower examples/classify.py --mode http
```

See `tower_of_baml/README.md` and
`tower_of_baml/docs/ARCHITECTURE.md` for the full design.

**Install pre-built binaries** (macOS arm64/x86_64, Linux x86_64):

```bash
curl -sSf https://raw.githubusercontent.com/gambitinc/baml-experimental/canary/install.sh | bash
```

The installer detects your platform, downloads the matching release
tarball, drops `tower` and `city` into `~/.local/bin/`, and checks for
the three runtime deps (`z3`, `baml-cli`, `claude` CLI). Maintainers
cutting a release: see `docs/RELEASE.md`.

`./city/` is the codebase-scale companion: walks an entire Python tree,
auto-classifies each file into a tower mode (or skips it), runs tower
on every candidate, and mirrors the result into a sibling BAML tree —
the original source is untouched. Loop-mode files declare their
precondition and spec via `@tower-pre:` / `@tower-spec:` docstring
annotations; everything else is fully automatic.

```bash
cd city && cargo build --release
./target/release/city \
    ../tower_of_baml/tests/sample_codebase \
    /tmp/sample_baml -v
```

A small fixture codebase lives at
`tower_of_baml/tests/sample_codebase/` covering arithmetic, string,
loop, and various non-transpilable patterns — useful for testing both
city and tower together.

### 2. BAML Hyperframes — a fast hypermedia framework
*Status: in progress.* A port of
[Hygen Hyperframes](https://github.com/jondot/hygen) re-tuned for
throughput under BAML-powered backends. Expected to live at
`./baml_hyperframes/` once the first milestone lands.

### 3. New BAML SDKs — Swift, first
*Status: Swift SDK in progress.* Upstream BAML ships Python,
TypeScript, Ruby, and Go clients via `baml-cli generate`. This fork
adds Swift as a first-class generator target, to be followed by other
languages driven by community demand. The codegen crate will live
alongside `baml_codegen_python/` and friends inside the BAML workspace.

### 4. Live BEP & changelog viewer
*Status: design phase.* Upstream BAML uses `beps/` for RFC-style BAML
Enhancement Proposals and a root `CHANGELOG.md` for release notes. This
fork ships a lightweight viewer that surfaces both streams in the
developer's editor / browser with diffing, status filters, and cross-
linking. Target: keep the authors and reviewers of language changes in
closer contact with end users during proposal review.

---

## Layout

```
baml-experimental/
├── baml/                     # upstream BAML language + compiler workspace (unchanged)
├── baml_language/            # upstream BAML language (unchanged)
├── baml-cli/                 # upstream CLI (unchanged)
├── beps/                     # upstream BAML Enhancement Proposals
├── CHANGELOG.md              # upstream changelog
├── ...                       # everything else from upstream
│
├── tower_of_baml/            # [NEW] Python→BAML transpiler + Z3 verifier
│   ├── README.md
│   ├── Cargo.toml
│   ├── baml_reference.md     # language reference embedded in LLM prompts
│   ├── docs/ARCHITECTURE.md  # pipeline, SMT methodology, extension points
│   ├── src/                  # Rust source
│   │   ├── main.rs
│   │   ├── prompts.rs
│   │   ├── baml_parse.rs
│   │   ├── python_parse.rs
│   │   └── verify/           # three SMT verifiers
│   ├── examples/             # Python sources + verified BAML outputs
│   └── tests/sample_codebase/ # fixture corpus exercised by city
│
├── city/                     # [NEW] codebase-scale runner over tower
│   ├── README.md
│   ├── Cargo.toml
│   └── src/                  # main.rs (CLI), classify.rs, runner.rs
│
├── baml_hyperframes/         # [NEW, in progress] hypermedia framework
├── codegen_swift/            # [NEW, in progress] Swift SDK generator
└── bep_viewer/               # [NEW, in progress] live BEP + changelog UI
```

Everything outside the `[NEW]` directories is upstream BAML; it should
track `github.com/BoundaryML/baml`'s `canary` branch and carry no local
modifications. If you want to build or use core BAML, use the unchanged
upstream directories exactly as the [upstream README](README-DEV.md)
describes.

---

## Relationship to upstream

The four features above are maintained here until one of them is ready
to propose upstream as a BEP. This fork is not intended to diverge from
BAML permanently — each experiment should graduate to the main project
or be retired based on usage and feedback.

Contributions welcome; please open an issue describing which of the four
tracks you want to work on.

## License

Inherits the upstream BAML license. See [LICENSE](LICENSE).
