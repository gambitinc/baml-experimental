# Tower of BAML — Architecture

> **Audience:** Anyone extending `tower`, debugging a verifier, or porting
> the approach to a new source language / target DSL / SMT theory.
>
> **Scope:** The `tower_of_baml_main` Rust binary. The sibling
> `tower_of_baml_py` is feature-equivalent; this document describes the
> Rust crate because that's where future work lives.

---

## 1. What tower does

Given a Python source file with a single top-level function, tower:

1. Generates a candidate BAML translation with `claude -p`.
2. Rejects any candidate that doesn't parse + typecheck via
   `baml-cli run --list`.
3. Rejects any candidate that Z3 cannot prove equivalent to the Python
   source over *all* possible inputs.
4. Writes the first accepted candidate to a `.baml` file.

If you squint, it is the pipeline from the LLMLift paper
(Bhatia et al., arXiv:2406.03003) specialized to a BAML target: phase
1 (candidate generation), optional phase 2 (invariant generation), and
phase 3 (SMT-LIB verification) all live in one `tower` invocation.

## 2. High-level pipeline

```
   user CLI
      │
      ▼
  Python source ───► inspect_python()     find top-level `def`, read its
                                           name and parameter list
      │
      ▼
  build_prompt() ──► reference + task + source
      │                    (see src/prompts.rs)
      ▼
  loop k times:
      │
      ▼
  call_claude(prompt) ─► response text
      │
      ▼
  extract_baml_block() ─► one ```baml fenced block
      │
      ▼
  compile_check() ─► `baml-cli run --from <tmp> --list`
      │           │  Bex loads & typechecks the project.
      │           │  Non-zero exit ⇒ reject, try next candidate.
      │           ▼
      ▼  (only reached if compile_check passed)
  run_verifier(mode) ─► one of four Z3-backed provers
      │           │
      │           ├─ Mode::Arithmetic  → Z3 integer theory
      │           ├─ Mode::Loop        → Z3 integer + Hoare triples
      │           ├─ Mode::String      → Z3 string theory
      │           └─ Mode::Http        → Z3 string theory over
      │                                   sentinel-partitioned HTTP bodies
      │           │
      │   Result is (proven: bool, VerifyResult)
      ▼
  if proven, write accepted BAML and exit 0.
  if all k candidates fail, emit the run-log and exit 1.
```

Each stage can reject a candidate; only candidates that survive **all**
stages are accepted. The stages are deliberately ordered by cost:
cheapest rejection (compile) first, most informative rejection
(counterexample) last.

## 3. Module layout

```
src/
├── main.rs                  clap CLI, the k-candidate loop,
│                            subprocess wrappers for claude + baml-cli
├── prompts.rs               the baml_reference.md string (embedded via
│                            include_str!) and four task templates
├── python_parse.rs          AST walk via rustpython-parser →
│                            Z3 Int or Z3 String expressions
├── baml_parse.rs            hand-rolled BAML tokenizer + recursive-descent
│                            parsers for expressions and function blocks
└── verify/
    ├── mod.rs               shared result types (VerifyResult,
    │                         ObligationOutcome) with serde derives
    ├── arithmetic.rs        prove py_expr == baml_expr for integers
    ├── loop_.rs             prove three Hoare-triple obligations
    ├── string_concat.rs     prove py_expr == baml_expr for strings
    └── http.rs              render both sides with sentinel inputs,
                              normalize, prove byte-identity over all
                              possible input strings via Z3 string theory
```

Everything else (the language reference, the Python examples) is data,
compiled in or shipped next to the binary.

## 4. Prompt assembly (prompts.rs)

Three layers, concatenated in order:

1. **Language reference** — `baml_reference.md`, embedded into the binary
   with `include_str!`. Tells the LLM the full grammar it's allowed to
   emit. Plays the "formal semantics of target DSL operators" role from
   LLMLift §2.2.2 Phase 1.
2. **Task template** — mode-specific (`ARITHMETIC_TASK`, `LOOP_TASK`,
   `STRING_TASK`). Declares which function name to target, which sort of
   body is expected, and any side constraints (for loop mode: require a
   `// @invariant:` comment).
3. **Python source** — inlined verbatim under a fenced block.

`prompts::build(task, py_func, py_params, baml_func, source)` does the
template substitution and concatenation. Nothing clever — it's three
`String::replace` calls followed by a `format!`.

## 5. LLM and compile stages

### 5.1 `call_claude` (main.rs)

Spawns `claude -p --tools "" --model <m> --output-format text
--no-session-persistence`, pipes the prompt to stdin, captures stdout.
No API key — `claude auth` handles auth. `--tools ""` disables all Claude
Code tools so we get a pure text response. `--no-session-persistence`
avoids filling `~/.claude/projects` with one session per candidate.

Errors:

- Non-zero exit → `RuntimeError` propagated up the attempt loop; recorded
  as `llm_error` and the loop tries the next candidate.
- Missing fenced block in output → `no_baml_block` verdict.

### 5.2 `extract_baml_block` (main.rs)

Two regex passes: first ` ```baml ... ``` `, then ` ``` ... ``` ` as a
fallback. Stripping the fence is deliberate — the BAML compiler doesn't
know what a markdown fence is.

### 5.3 `compile_check` (main.rs)

Writes the candidate to `<binary_dir>/.tower_tmp/candidate.baml` and
invokes `baml-cli run --from <tmp> --list`. Two things worth knowing:

- `baml-cli run --list` **compiles the whole project** (lexer → parser →
  HIR → PPIR → TIR → MIR → bytecode) before listing available targets.
  Any error in any stage surfaces as a non-zero exit + formatted
  diagnostics on stderr.
- We use `--list` specifically because it does not execute the program.
  No LLM calls happen at this stage, no network. Purely local parse +
  typecheck.

If exit is non-zero, stderr is captured as `compile_output` in the log
(truncated to 500 chars) and the candidate is rejected with a
`compile_failed` verdict.

## 6. Verification stages

The heart of the tool. All four verifiers produce a
`VerifyResult { verdict, ... }` and a `proven: bool`. They never mutate
shared state; each holds its own Z3 `Context` for the duration of one
proof.

### 6.1 Arithmetic (verify/arithmetic.rs)

**Claim we prove.** `∀ x, y, ... ∈ ℤ. py(x, y, ...) == baml(x, y, ...)`.

**How.**

1. Create a `z3::Context`.
2. For each Python parameter name, create a fresh `Int::new_const(&ctx, name)`
   and insert into a `HashMap<String, Dynamic>` (the env).
3. Call `python_parse::extract_int_fn` which finds the named function in
   the Python AST (via `rustpython-parser`) and walks its return
   expression node-by-node into a Z3 `Int<'ctx>`.
4. Call `baml_parse::find_function` + `LogicParser::parse` on the BAML
   body to get the parallel Z3 expression, also an `Int<'ctx>`.
5. `solver.assert(&py_expr._eq(&baml_expr).not())` — i.e. **ask for a
   model where the two expressions differ**.
6. `solver.check()`:
   - `Unsat` → no such model ⇒ they're equal for every input ⇒
     `proven = true`, verdict = `"proven_equivalent"`.
   - `Sat` → Z3 hands back a concrete counterexample. We read each
     parameter out of the model and include it in the report.
   - `Unknown` → solver gave up (shouldn't happen for linear integer
     arithmetic but we handle it).

**Why this is a proof.** We didn't run the program on any input. We
encoded both sides as symbolic integer expressions and asked SMT: "could
there be any integers where they disagree?" `unsat` on that query is
exactly the formal statement `∀ x, y. py == baml`.

### 6.2 Loop (verify/loop_.rs)

**Claim we prove.** Given a user-supplied precondition `pre` and
specification `spec`, the BAML loop computes `spec` for every state
satisfying `pre`. The LLM provides a loop invariant as a `// @invariant:`
comment directly above the `while`.

**Three Hoare-triple obligations, each one a Z3 query.** Let:

- `Pre`   — `pre` (parsed via `LogicParser` into a Z3 Bool)
- `Inv`   — the invariant (LLM-supplied, parsed same way)
- `Cond`  — the `while` condition
- `Body`  — the loop body, represented as a list of `(var, new_value)`
- `Inits` — the `let` bindings before the loop, same shape
- `Ret`   — the expression returned after the loop
- `Spec`  — user-supplied expected return value

The three obligations:

| # | Name | Formula |
|---|---|---|
| 1 | Init | `Pre ⇒ Inv[x ↦ init_x for each x]` |
| 2 | Preservation | `Inv ∧ Cond ⇒ Inv[x ↦ body_x]` |
| 3 | Post | `Inv ∧ ¬Cond ⇒ Ret == Spec` |

Each obligation is proved the same way as the arithmetic verifier:
assert its negation, check sat, `unsat` = discharged. All three must
discharge; any `sat` result hands back a concrete counterexample (a
labeled assignment to the loop variables that breaks the obligation)
and the verdict becomes `"init_failed"` / `"preservation_failed"` /
`"post_condition_failed"`.

**Substitution.** `Inv[x ↦ e]` is `z3::ast::Bool::substitute(&inv, &[(&x, &e)])`.
We collect `(param_var, new_expr)` pairs once, then apply them in one
call. The Z3 API requires the pairs to share a concrete type (we use
`Int`), so the substitution helper in loop_.rs is typed `&[(Int, Int)]`
rather than the variadic `Dynamic` form.

**Parser extension.** `LogicParser` is the same parser used by the
arithmetic verifier for BAML bodies, but with `cmp_expr` + `and_expr`
+ `or_expr` + `not_expr` layers so it also handles predicates. It
returns `Expr::Int | Expr::Bool` and lets callers demand a particular
sort via `.into_int()` / `.into_bool()`.

### 6.3 String concat (verify/string_concat.rs)

**Claim we prove.** `∀ s1, s2, ... ∈ String. py(s1, ...) == baml(s1, ...)`.

Same shape as arithmetic, substituting `z3::ast::String` for
`z3::ast::Int` and `Z3String::concat` for `Int::add`. The Python side
handles `ast::BinOp(+)` (regular concatenation) and `ast::JoinedStr`
(f-strings) — they're translated to the same `z3.Concat` tree.

**Why the AST shapes differ yet Z3 says unsat.** Python's AST for
`"a" + b + c + "d"` is left-associated:
`Concat(Concat(Concat("a", b), c), "d")`. Our BAML parser builds a
flat `Concat("a", b, c, "d")`. Z3's string theory treats `Concat` as
associative as an axiom, so the two forms are provably equivalent
without any canonicalization on our end.

### 6.4 HTTP (verify/http.rs)

**Claim we prove.** For a single `str` parameter `text`, every possible
value produces a byte-identical outgoing HTTP request on both sides.
Formally:

  `∀ text ∈ String. py_render(text) == baml_render(text)`

where `py_render` / `baml_render` are the request-construction prefixes
of the respective programs — method + url + headers + body — without
the network call itself.

**The challenge.** Arithmetic and string modes extract Z3 expressions
directly from the program text. HTTP is heavier: Python's request body
comes from a dict literal + `json.dumps`, whose output depends on
dict-ordering conventions, key sorting, JSON escaping, etc. We don't
want to reimplement Python's JSON serializer inside the verifier.

**The approach.** Render both sides concretely with a sentinel input,
normalize, then pick the proof apart over *just the input-dependent
slab of the body* with Z3 string theory. Six steps:

1. **Render Python.** Write a wrapper script that monkey-patches
   `http.client.HTTPSConnection.__init__` + `.request()` to capture
   their arguments. Import the user's module via
   `importlib.util.spec_from_file_location`, call the target function
   with `SENTINEL = "xSENTINELTEXTPLACEHOLDER7f3a2ex"`, then
   `raise SystemExit(0)` before any bytes leave the process. The
   monkey-patch records method / url / headers / body. No network I/O.
   Also sets `OPENAI_API_KEY=<dummy>` so reads of `os.environ` don't
   fail and the Authorization header contains a known sentinel.

2. **Render BAML.** Invoke
   `baml-cli run --from <dir> --function <Fn>$build_request
       --json-args '{"<param>": "<SENTINEL>"}' --output json`.
   BAML's compiler synthesizes a `$build_request` helper for every LLM
   function; it returns the rendered `baml.http.Request` struct without
   sending the request. Same dummy API key in the env.

3. **Normalize both.** Three passes:
   - **Headers** → lowercase keys. OpenAI, HTTP, and BAML all treat
     headers case-insensitively; BAML emits `content-type` while Python
     `http.client` writes `Content-Type`.
   - **Structured content** → unwrap. OpenAI accepts
     `"content": "X"` and `"content": [{"type":"text","text":"X"}]`
     equivalently. BAML emits the latter; Python produces the former.
     We rewrite the array form into a plain string.
   - **Body JSON** → re-serialize with `sort_keys=True` and
     `separators=(",", ":")`. Matches Python's canonical-JSON form and
     eliminates whitespace / key-order drift.

4. **Check input-independent fields.** Method, URL, `content-type`
   header, and `authorization` header are all completely determined by
   the source — they don't depend on the input. They must be
   byte-identical between sides. Any mismatch here fails immediately
   with a specific verdict (e.g. `"header_mismatch:authorization"`).

5. **Partition bodies at the sentinel.** Both normalized bodies must
   contain the SENTINEL string exactly once (we check this). Split each
   body at the sentinel position → `(py_prefix, py_suffix)` and
   `(baml_prefix, baml_suffix)`.

6. **The Z3 proof.** Declare a free `text: String`. Build:
   ```
   py_expr   = Concat(py_prefix_lit,   text, py_suffix_lit)
   baml_expr = Concat(baml_prefix_lit, text, baml_suffix_lit)
   ```
   Assert `py_expr != baml_expr`. `unsat` ⇒ proven equivalent for every
   possible `text`; `sat` ⇒ Z3 hands back a concrete counterexample
   input where the two implementations produce different request bodies.

**Scope caveats.**
- Currently requires exactly one `str` parameter (we don't yet handle
  multiple sentinels with disjoint partitions).
- Requires OpenAI-style chat completion shape: a POST to
  `/v1/chat/completions` with a `messages` array. Other API shapes
  would need their own normalizer.
- Requires the user's Python module to be importable (its transitive
  imports must resolve in the verifier's Python environment). For
  stdlib-only sources like the bundled examples, any Python 3.10+
  environment works.

**Why this is still "static" verification.** No LLM is invoked. No
network request is sent. The Python process exits before
`conn.request()` completes; BAML's `$build_request` is a compile-time
synthesized helper that never touches the wire. The SENTINEL trick is
just a way to decompose the request template into a Z3-comparable form
— we're proving a claim about all possible inputs, not running a
benchmark.

## 7. Parser design

### 7.1 BAML body extraction (`baml_parse::find_function`)

A regex locates the `function <Name>(params) -> Type {` header, then
we manually match braces to find the body's closing `}`. Regex alone
can't do this — BAML bodies have nested blocks (for/while/if), and
greedy regex matching over `{.*}` fails on nested braces.

Before regex, `strip_line_comments` runs over the source. It's *not*
a one-line regex — `"https://"` contains `//`, and a naive stripper
would eat part of the string literal. The stripper is a small state
machine that tracks whether the scanner is inside a double-quoted
string.

### 7.2 Expression parsers

Two hand-rolled recursive-descent parsers share a common `Tok` enum:

- **`LogicParser`** — arithmetic + comparison + logical. Precedence
  climbing: `or → and → not → cmp → add → mul → factor → primary`. The
  `cmp` layer is the entry point where `Expr::Int` can promote to
  `Expr::Bool`. Everything below `cmp` is integer-only.
- **`StringParser`** — just concatenation. `expr = primary ('+' primary)*`,
  `primary = STR | IDENT | '(' expr ')'`. The tokenizer is hand-rolled
  because Rust's `regex` crate tripped on the `"([^"\\]|\\.)*"`
  escaped-quote construct; the state machine is more predictable.

### 7.3 Python AST (`python_parse.rs`)

Uses `rustpython-parser`. Two entry points:

- `extract_int_fn(ctx, source, func_name, env) -> (params, Int)`
- `extract_string_fn(ctx, source, func_name, env) -> (params, String)`

Each walks the AST node-by-node:

| Python AST node | Int translation | String translation |
|---|---|---|
| `Expr::Name` | `env[id].as_int()` | `env[id].as_string()` |
| `Expr::Constant(Int)` | `Int::from_i64` | — (error) |
| `Expr::Constant(Str)` | — (error) | `String::from_str` |
| `Expr::BinOp(Add)` | `Int::add` | `String::concat` |
| `Expr::BinOp(Sub)` | `Int::sub` | (error) |
| `Expr::BinOp(Mult)` | `Int::mul` | (error) |
| `Expr::UnaryOp(USub)` | `.unary_minus()` | (error) |
| `Expr::JoinedStr` | (error) | walk each piece, `Concat` |

Anything outside this set becomes a `python-int:` or `python-str:`
parse error and the candidate is rejected with verdict
`"parse_error_python"`.

## 8. The SMT proof technique in one sentence

**To prove `∀ inputs. P(inputs)`, assert `¬P(inputs)` — the inputs are
free variables, so Z3 quantifies them existentially by default — and
hope for `unsat`.**

That double-negative is why `unsat` means "proven correct." Z3 has
decision procedures for linear integer arithmetic and for the theory
of strings with concatenation; both `Int::add/sub/mul` and
`String::concat` fall inside those decidable fragments, so our queries
terminate quickly (tens of milliseconds).

## 9. Error paths and verdict taxonomy

Every candidate attempt ends with exactly one verdict. The full
vocabulary:

- `"llm_error"` — the `claude` subprocess failed.
- `"no_baml_block"` — no ` ```baml ``` ` fence in the response.
- `"compile_tool_error"` — `baml-cli` couldn't be spawned at all.
- `"compile_failed"` — Bex emitted diagnostics.
- `"parse_error_python"` — our Python→Z3 walker hit an unsupported node.
- `"parse_error_baml"` — our BAML parser hit unexpected syntax.
- `"baml_parse_error"` — structural extraction (loop body) failed.
- `"invariant_parse_error"` — the `// @invariant:` expression didn't
  parse as a boolean.
- `"pre_parse_error"` / `"spec_parse_error"` — `--pre` / `--spec`
  arguments didn't parse (loop mode only).
- `"no_invariant_comment"` — loop mode, BAML missing the `@invariant`.
- `"no_spec"` — loop mode invoked without `--spec`.
- `"param_mismatch"` — Python and BAML parameter lists didn't line up.
- `"counterexample"` — SMT returned `sat`; the report includes the
  concrete values Z3 found.
- `"init_failed"` / `"preservation_failed"` / `"post_condition_failed"` —
  one of the three Hoare obligations returned `sat`.
- `"http_mode_param_count"` — http mode got a function with zero or
  more than one parameter.
- `"python_render_failed"` / `"baml_build_request_failed"` — http
  mode: the monkey-patched Python subprocess exited non-zero, or
  BAML's `$build_request` helper errored.
- `"py_normalize_failed"` / `"baml_normalize_failed"` — the captured
  request couldn't be canonicalized (bad JSON body, unexpected shape).
- `"method_mismatch"` / `"url_mismatch"` / `"header_mismatch:<name>"` —
  input-independent parts of the HTTP request disagree on both sides.
- `"python_sentinel_count"` / `"baml_sentinel_count"` — http mode:
  the SENTINEL substring appears in the normalized body zero or multiple
  times on one side, so partitioning is ambiguous.
- `"proven_equivalent"` — all relevant SMT queries returned `unsat`.
  **Only this verdict causes the CLI to exit 0 and write the output.**
- `"unknown"` — the solver timed out or gave up.

The run log (`--log <path>`) captures every candidate's verdict plus
whatever structured data the verifier produced (the Z3 expression
strings, counterexamples, per-obligation outcomes).

## 10. Extending tower

### Adding a new verification mode

1. Add a variant to `Mode2` in `main.rs`.
2. Add a task template string in `prompts.rs`.
3. Add a module under `src/verify/` exposing
   `pub fn prove(...) -> Result<(bool, VerifyResult)>`.
4. Register the mode in `run_verifier` in `main.rs`.

Nothing else changes. The loop, logging, compile check, output path,
and CLI flags all stay the same.

### Using the BAML compiler directly instead of subprocess

The current design shells out to `baml-cli run --list`. Since tower
lives in `baml/research/`, it could alternatively depend on the
sibling crates `baml_project`, `baml_compiler2_ast`, etc., and load +
typecheck a BAML project in-process. Upsides: structured
`Diagnostic`s instead of stderr scraping, no process spawn, better
error messages. Downside: tight coupling to BAML's internal crate
versions. `Cargo.toml` would gain `path = "../baml_language/crates/..."`
dependencies. This is the natural next step if tower ships alongside
`baml-cli` rather than as a standalone research tool.

### Using the real BAML AST instead of regex

Same move. `baml_compiler2_tir` exposes a typed AST that our BAML
parsers are currently approximating with regex + hand-rolled
recursive descent. Swapping in the real AST would:

- Support every BAML expression form (we currently accept a small
  subset).
- Eliminate the string-literal-aware comment stripper (the real lexer
  handles that).
- Give precise source spans for counterexamples.

Not required for the current four modes — the regex approach is
enough for straight-line arithmetic, a single-loop structure, string
concatenation, and http's `client<llm>` / `function` / `prompt` block
shapes — but will be needed for anything more ambitious (conditionals,
user classes, higher-order functions).

---

## Appendix A — Worked example: phase 1, end to end

Python: `def add(x, y): return x + y`.

1. `inspect_python` returns `PySignature { name: "add", params: ["x", "y"] }`.
2. `pascal_case("add")` → `"Add"`.
3. Prompt = reference + arithmetic task template + source. ≈ 5.5 KB.
4. `call_claude` returns (after ~4 seconds):
   ```
   ```baml
   function Add(x: int, y: int) -> int {
       return x + y;
   }
   ```
   ```
5. `extract_baml_block` yields the inner BAML.
6. `compile_check` writes it to `.tower_tmp/candidate.baml`, runs
   `baml-cli run --from .tower_tmp --list`, gets exit 0.
7. `verify::arithmetic::prove`:
   - env = `{x: Int::new_const("x"), y: Int::new_const("y")}`
   - py_expr = `x + y` (from walking the Python return)
   - baml_expr = `x + y` (from LogicParser on the BAML body)
   - Solver asserts `(distinct (+ x y) (+ x y))`.
   - `check_sat()` returns `Unsat`.
   - Returns `(true, VerifyResult { verdict: "proven_equivalent", ... })`.
8. `main.rs` writes `examples/add.baml` and exits 0.

Total wall time: ~5 seconds (dominated by the LLM call). Total SMT
time: single-digit milliseconds.

## Appendix B — What the paper calls each of our stages

For the reader cross-referencing Bhatia et al.:

| Paper | Tower |
|---|---|
| §2.2.2 Phase 1 "Program Summary Generation" | `call_claude` with `prompts::build` |
| §2.2.2 Phase 2 "Invariant Generation" | loop mode: `// @invariant:` comment (emitted by the LLM alongside the BAML) |
| §2.2.2 Phase 3 "Formal Verification" | `verify::*::prove` with Z3 |
| §2.2.2 Phase 4 "Code Generation" | trivial — the accepted candidate IS BAML, no extra step |

The paper's LLMLift tool targeted Spark, TACO, Domino, and a tensor
processing IR. Tower targets BAML. The machinery transfers cleanly
because the proof obligations (`∀σ. S(σ) = T(σ)` and the three Hoare
triples) are DSL-agnostic; what changes per target is which SMT theory
the final `solver.assert(...)` lives in.

HTTP mode is a minor extension of the Phase-3 pattern, not a new
phase. The request-template-with-sentinel trick is our own contribution
on top of LLMLift's methodology — the paper covers programs whose
specs can be expressed directly in SMT-LIB, while HTTP-request
construction has an opaque step (JSON serialization) that we side-step
by rendering concretely with a placeholder and checking residual
prefix/suffix equality.
