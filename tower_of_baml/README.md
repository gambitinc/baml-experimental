# tower_of_baml (Rust)

Rust port of `tower_of_baml_py`. Four verification modes (arithmetic,
loop, string, http), same LLM backend (`claude -p`), same SMT backend
(Z3). Single static binary.

## Build prereqs

- Rust toolchain (tested on 1.94)
- Z3 library and headers. On macOS: `brew install z3 pkg-config`. The
  crate needs `Z3.h` (via `BINDGEN_EXTRA_CLANG_ARGS`) and `libz3` (via
  `rustflags -L ...`). `.cargo/config.toml` wires both.
- A `claude` CLI logged in (`claude auth status` → `loggedIn: true`)
- `baml-cli` on PATH with the `run` subcommand

## Build

```bash
cargo build --release
# binary at target/release/tower
```

First build is ~30 seconds (rustpython-parser has large generated files).
Incremental builds are ~7 seconds.

## Use

```bash
target/release/tower <python_file> --mode {arithmetic,loop,string,http} [options]
```

| Flag | Default | Meaning |
|---|---|---|
| `--mode M` | (required) | `arithmetic`, `loop`, `string`, or `http` |
| `-o PATH` | `<source>.baml` | Output path |
| `-k N` | `5` | Max LLM candidates |
| `--model NAME` | `sonnet` | Claude model alias |
| `--baml-func NAME` | PascalCase of Python func | Override BAML function name |
| `--pre EXPR` | `true` | Loop-mode precondition |
| `--spec EXPR` | — | Loop-mode expected return (required for loop) |
| `-v` | off | Per-candidate verdicts |
| `--log PATH` | — | Full JSON run log |

### Modes at a glance

| Mode | When to use | Z3 theory | Extra flags | Notes |
|---|---|---|---|---|
| `arithmetic` | `def f(...) -> int: return <int expr>` | integer | — | `+`, `-`, `*`, unary `-` |
| `loop`       | `while` loop with integer state, return at end | integer + Hoare triples | `--pre`, `--spec` | LLM emits a `// @invariant:` comment with the inductive loop invariant |
| `string`     | `def f(...) -> str: return <concat>` | string | — | `+`, f-strings, literal + param |
| `http`       | `def f(text: str) -> str:` that POSTs to `/v1/chat/completions` via `http.client` | string | — | LLM emits a `client<llm>` block + function; verifier uses BAML's `$build_request` synthetic function to render the outgoing HTTP request without sending it |

### Examples

```bash
target/release/tower examples/add.py --mode arithmetic -v
target/release/tower examples/sum_to.py --mode loop \
  --pre "n >= 0" --spec "n*(n+1)/2" -v
target/release/tower examples/build_url.py --mode string -v
target/release/tower examples/classify.py --mode http -v
```

All four succeed on first attempt against the bundled examples.

## File layout

```
tower_of_baml_main/
├── Cargo.toml
├── .cargo/config.toml           # z3 include + lib paths
├── baml_reference.md            # compiled in via include_str!
├── src/
│   ├── main.rs                  # clap CLI + candidate loop + subprocess wrappers
│   ├── prompts.rs               # task templates
│   ├── baml_parse.rs            # LogicParser + StringParser for BAML bodies
│   ├── python_parse.rs          # rustpython-parser → Z3 (Int and String)
│   └── verify/
│       ├── mod.rs               # VerifyResult / ObligationOutcome types
│       ├── arithmetic.rs
│       ├── loop_.rs             # Hoare-triple discharge via z3.substitute
│       ├── string_concat.rs
│       └── http.rs              # Python monkey-patch + BAML $build_request +
│                                #   sentinel-partitioned Z3 string equivalence
└── examples/
    ├── add.py, sum_to.py, build_url.py, classify.py
```

## What's the same as the Python version

- Command-line interface for arithmetic / loop / string modes
- Prompt assembly (language reference + task template + source)
- `claude -p --tools "" --model <m> --output-format text --no-session-persistence`
  as the LLM backend
- `baml-cli run --from <tmp> --list` for compile-check
- Z3 queries: arithmetic = prove py_expr == baml_expr via Int theory;
  loop = three Hoare triples; string = Concat equivalence via string theory
- **http mode is Rust-only** — no Python-side counterpart was built before
  the port

## What's different

- Expression parsers collapsed: one `LogicParser` handles arithmetic,
  comparison, and logical operators (Python had three overlapping parsers).
- Hand-rolled string-literal tokenizer for BAML (Rust regex's
  `[^"\\]|\\.` construct tripped on the escape combinations).
- Comment stripper is string-literal aware — `"https://"` is no longer
  mistaken for a comment inside a URL.
- All errors are structured via `anyhow::Result` + `serde_json`-serializable
  `VerifyResult` / `ObligationOutcome`.

## Methodology

Adapted from Bhatia et al., *Verified Code Transpilation with LLMs*
(NeurIPS 2024, [arXiv:2406.03003](https://arxiv.org/abs/2406.03003)). See
`../orion/docs/experiment_alpha.md` for the three-phase proof of concept
this tool generalizes.
