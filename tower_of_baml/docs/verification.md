# Verification in Tower

> **Audience:** Anyone using tower to prove Python ↔ BAML equivalence,
> extending a verification mode, or debugging a failing proof. This is
> the single canonical reference for how the five verification modes
> work — arithmetic, string, loop, http (runtime), and http_static.
>
> **Related docs:** `docs/ARCHITECTURE.md` (overall tower pipeline,
> modules, CLI), `../city/docs/ARCHITECTURE.md` (batch orchestration).

---

## Table of contents

1. [The big picture](#1-the-big-picture)
2. [The SMT methodology](#2-the-smt-methodology)
3. [Mode: `arithmetic`](#3-mode-arithmetic)
4. [Mode: `string`](#4-mode-string)
5. [Mode: `loop`](#5-mode-loop)
6. [Mode: `http` (runtime)](#6-mode-http-runtime)
7. [Mode: `http_static` (AST-only)](#7-mode-http_static-ast-only)
8. [HTTP proof core: sentinel partitioning](#8-http-proof-core-sentinel-partitioning)
9. [Normalization — making both sides comparable](#9-normalization--making-both-sides-comparable)
10. [Multi-parameter proofs](#10-multi-parameter-proofs)
11. [Verdict taxonomy](#11-verdict-taxonomy)
12. [What we don't prove](#12-what-we-dont-prove)
13. [Extending tower](#13-extending-tower)
14. [Appendix A — Worked examples per mode](#14-appendix-a--worked-examples-per-mode)

---

## 1. The big picture

Tower's job is to prove that a BAML translation of a Python function is
equivalent to the Python source. "Equivalent" has a precise meaning that
varies by mode, but the shape of the proof is uniform:

```
Python source ─┐
               ├─► SMT formula ─┐
BAML source  ──┘                ├─► Z3 check
                                 └─► unsat (proven)  or  sat + counterexample
```

Every mode:

1. Extracts a formal representation of both sides (AST walk for static
   modes; runtime capture for `http`).
2. Encodes the equivalence claim as a Z3 constraint.
3. Asserts the **negation** of the claim and asks Z3 if a satisfying
   assignment exists.
4. Reports `proven_equivalent` on `unsat`, `counterexample` on `sat`.

The five modes differ in:

- What they extract (an arithmetic expression? a loop program? an HTTP
  request?)
- Which SMT theory they use (integers? strings? both plus quantified
  loop invariants?)
- Whether Python gets executed (static modes: no; `http`: yes, briefly
  with a monkey-patch)

| Mode | Python pattern | SMT theory | Extra input |
|---|---|---|---|
| `arithmetic` | `def f(x: int, y: int) -> int: return <expr>` | integer | — |
| `string` | `def f(a: str, b: str) -> str: return <concat>` | string (Concat) | — |
| `loop` | `while` loop with accumulator, closed-form return | integer + quantified invariant | `--pre`, `--spec`, `// @invariant:` |
| `http` | any Python that builds an HTTP request | string (Concat over bytes) | Python runtime + monkey-patch |
| `http_static` | Python using a recognized SDK (openai, anthropic, litellm) | string (Concat) | SDK contract registry |

Verification happens as the last stage of tower's candidate loop — the
LLM generates a BAML candidate, Bex compile-checks it, then one of the
modes above proves (or rejects) equivalence to the Python source. A
candidate becomes the accepted translation only if all stages pass.

---

## 2. The SMT methodology

All proofs rest on the same trick: **to prove `∀ x. P(x)`, assert
`∃ x. ¬P(x)` and hope Z3 returns `unsat`.**

Z3 is a decision procedure for "does there exist an assignment
satisfying this formula?" Universal claims aren't natively expressible,
but their negation is. `unsat` on `¬P` is a formal proof of `P`.

Concretely, for an equivalence proof `∀ x. f(x) == g(x)`:

```
let x = Int::new_const(ctx, "x")    // free variable
let f_expr = translate_python_to_z3(source_fn, x)
let g_expr = translate_baml_to_z3(baml_fn, x)
solver.assert(f_expr != g_expr)     // the negation
match solver.check() {
    Unsat => "proven equivalent",
    Sat   => "counterexample: " + solver.model(),
    Unknown => "solver gave up",
}
```

This works because:

- The free variable `x` is existentially quantified by default in SMT.
- `assert(P)` means "add P as a constraint; find assignments satisfying
  all constraints."
- So `assert(f != g)` is asking "find an x where f(x) ≠ g(x)."
- `unsat` means no such x exists — i.e. `f(x) == g(x)` for every x.

When Z3 returns `sat`, the model has concrete values for every free
variable. We read them back and include them in the verdict as a
counterexample witness. This is strictly more useful than a binary
pass/fail — it tells the developer exactly which input the two
implementations disagree on.

For multi-input proofs (a function with parameters `x, y, z`), each
parameter gets its own free variable. The claim `∀ x, y, z. P(x, y, z)`
becomes `assert(¬P(x, y, z))` with three free vars. Z3 searches over
their joint space.

### SMT theories we use

Each mode picks the Z3 theory that fits its extraction:

- **Linear integer arithmetic** (`Int`): arithmetic mode. Supports
  `+`, `-`, `*`, unary negation, integer division, comparisons.
  Complete decision procedure — Z3 always returns sat or unsat,
  never unknown, for our usage.
- **Theory of strings** (`String`): string mode, http mode, http_static
  mode. Supports `Concat`, `Length`, equality, inequality. Decidable
  fragment for our usage (string-concat + equality is in the decidable
  word-equation subset).
- **Nonlinear integer arithmetic + quantifiers**: loop mode. Invariant
  obligations use `*` for closed-form sums like `n*(n+1)/2`. Z3 handles
  this robustly for the modest complexity of our loops.

Every mode's proof completes in single-digit milliseconds in practice;
the LLM call and the `baml-cli` compile step dominate tower's wall
time.

---

## 3. Mode: `arithmetic`

Prove `∀ params ∈ ℤⁿ. python_fn(params) == baml_fn(params)`.

### What's supported

A Python function whose body is a single `return <expr>;` where `<expr>`
is a pure integer expression:

```python
def add(x: int, y: int) -> int:
    return x + y

def linear(m: int, x: int, b: int) -> int:
    return m * x + b

def fib_combine(a: int, b: int) -> int:
    return (a + b) + (b - a)
```

Supported operators: `+`, `-`, `*`, unary `-`, integer division `/`,
parentheses. Integer literals (including negative literals via unary
minus).

The BAML target has the matching shape:

```baml
function Add(x: int, y: int) -> int {
    return x + y;
}
```

### How extraction works

**Python side** — `rustpython-parser` produces an AST. We find the
function by name, locate its `Return` statement, and recursively
translate the `Expr` tree to a Z3 integer expression:

| Python AST node | Z3 translation |
|---|---|
| `ast.Name("x")` | `env["x"]` (pre-declared `Int::new_const`) |
| `ast.Constant(42)` | `Int::from_i64(ctx, 42)` |
| `ast.BinOp(L, Add(), R)` | `Int::add(ctx, &[&L_z3, &R_z3])` |
| `ast.BinOp(L, Sub(), R)` | `Int::sub(ctx, &[&L_z3, &R_z3])` |
| `ast.BinOp(L, Mult(), R)` | `Int::mul(ctx, &[&L_z3, &R_z3])` |
| `ast.UnaryOp(USub(), E)` | `E_z3.unary_minus()` |

Unsupported nodes (function calls, indexing, attribute access) cause
extraction to bail with `parse_error_python` — the arithmetic mode is
deliberately narrow.

**BAML side** — a hand-rolled recursive-descent parser in
`verify/arithmetic.rs::Parser`. Grammar:

```
expr   = term (('+' | '-') term)*
term   = factor (('*' | '/') factor)*
factor = '-' factor | primary
primary = INT | IDENT | '(' expr ')'
```

Translates to the same Z3 tree shape. We also support body-level
`// ...` line comments (stripped before parsing) and whitespace.

### The proof

```rust
let env = params.iter().map(|p| (p, Int::new_const(ctx, p))).collect();
let py   = translate_python(py_source, env)?;
let baml = translate_baml(baml_source, env)?;
solver.assert(&py._eq(&baml).not());
match solver.check() {
    Unsat => return Ok((true, "proven_equivalent")),
    Sat => return Ok((false, counterexample_from_model(solver))),
    Unknown => return Ok((false, "unknown")),
}
```

That's the entire arithmetic verifier. Roughly 100 lines total in
`verify/arithmetic.rs`.

### What the proof gives you

Because Z3 handles linear integer arithmetic completely, `unsat` is a
mathematical proof that the two expressions agree on every element of
`ℤⁿ` — every possible integer tuple, not just a test suite's worth.
This catches algebraic refactors correctly:

- `x + y` vs `y + x` → proven (commutativity)
- `(x + y) + z` vs `x + (y + z)` → proven (associativity)
- `2 * x` vs `x + x` → proven
- `x - y` vs `x + (-y)` → proven

And rejects real divergences:

- `x + y` vs `x - y` → counterexample `y = 1` (different for `x = 0`)
- `x * y` vs `x + y` → counterexample `x = 2, y = 3`
- `x * x` vs `x + x` → counterexample `x = 3` (9 vs 6)

### Scope caveats

- No floats (would need real-arithmetic theory, more expensive).
- No conditionals (would need ITE expressions, doable).
- No loops (use `loop` mode).
- No function calls (would need inlining or recursive unrolling).

### When to use it

Whenever the Python function body is a pure arithmetic expression.
Think mathematical utility functions, coordinate transforms, hash
functions with integer-only ops, accumulator combinators.

---

## 4. Mode: `string`

Prove `∀ params ∈ Stringⁿ. python_fn(params) == baml_fn(params)`.

### What's supported

A Python function whose body is a single `return <expr>;` where `<expr>`
is a pure string expression — concatenation, literals, parameters:

```python
def build_url(host: str, path: str, token: str) -> str:
    return "https://" + host + path + "?token=" + token

def greet(name: str, punct: str) -> str:
    return "Hello, " + name + punct
```

F-strings work too:

```python
def greet(name: str) -> str:
    return f"Hello, {name}!"
```

Both desugar to the same Z3 `Concat` expression.

### How extraction works

**Python side** uses the built-in `ast` to walk the return expression:

| Python AST node | Z3 translation |
|---|---|
| `ast.Name("x")` | `env["x"]` (pre-declared `String::new_const`) |
| `ast.Constant("lit")` | `String::from_str(ctx, "lit")` |
| `ast.BinOp(L, Add(), R)` | `String::concat(ctx, &[&L_z3, &R_z3])` |
| `ast.JoinedStr` (f-string) | `Concat` over literal parts and `FormattedValue`s |

**BAML side** is a mini recursive-descent parser in
`verify/string_concat.rs`:

```
expr    = primary ('+' primary)*
primary = STRING_LIT | IDENT | '(' expr ')'
```

Hand-rolled because the Rust `regex` crate tripped on escape
combinations inside character classes (`[^"\\]|\\.`). The tokenizer
walks the body character-by-character, respecting double-quoted string
literals with standard escape sequences (`\n`, `\t`, `\"`, etc.).

### The proof

Identical shape to arithmetic, but with `String` instead of `Int`:

```rust
let env = params.iter().map(|p| (p, String::new_const(ctx, p))).collect();
let py   = translate_python_string(py_source, env)?;
let baml = translate_baml_string(baml_source, env)?;
solver.assert(&py._eq(&baml).not());
solver.check()
```

### Associativity is free

Python's AST for `"a" + b + c + "d"` is left-associated:
`Concat(Concat(Concat("a", b), c), "d")`. Our BAML parser produces a
flat `Concat("a", b, c, "d")`. Z3's theory of strings treats `Concat`
as associative as an axiom, so both shapes are provably equal without
any canonicalization on our end.

### What gets rejected

- Python: anything that isn't a string literal, a string parameter, or
  `+` concatenation. Method calls (`.format()`, `.join()`, `.upper()`)
  bail with `parse_error_python`.
- BAML: same restrictions.

### When to use it

Whenever the Python function builds a string via concatenation — URL
builders, message formatters, template-style code. If the function
uses `.format()` or `%`-formatting, those need manual rewriting to `+`
or f-strings first.

---

## 5. Mode: `loop`

Prove correctness of a Python `while` loop against a closed-form
specification, using a user-supplied Hoare invariant.

### The proof obligations

Classical program-verification setup. Given:

- **Pre-condition** `pre`: a predicate over parameters that must hold
  at entry
- **Loop condition** `cond`: the `while <cond>` test
- **Invariant** `inv`: a predicate over the loop's state variables
  (parameters + let-bound locals)
- **Body**: a sequence of `<var> = <expr>;` assignments updating the
  state
- **Post-condition** `spec`: the expected return value as a closed-form
  expression

Three Hoare triples, each a Z3 query:

1. **Initialization**: `pre ∧ (inits) ⇒ inv` — after the `let`
   declarations but before the loop, the invariant holds.
2. **Preservation**: `inv ∧ cond ⇒ inv[body-effects applied]` — if the
   invariant holds and we execute one iteration of the body, the
   invariant still holds.
3. **Post-condition**: `inv ∧ ¬cond ⇒ return_expr == spec` — on exit
   from the loop, the return value equals the spec.

All three must return `unsat` on their negations. If any returns `sat`,
Z3 provides a concrete counterexample (specific values of the state
variables that break that particular obligation) and we report which
obligation failed: `init_failed`, `preservation_failed`, or
`post_condition_failed`.

### User inputs required

Loop mode can't derive the spec automatically — the point of the spec
is the "what does this program do" claim we're proving, and asking the
tool to derive it would be circular. Three pieces come from the user:

1. **`--pre EXPR`** — a precondition on parameters (default: `true`).
   For `sum_to`, this is `n >= 0` because we can't prove anything
   about negative `n` without special-casing.
2. **`--spec EXPR`** — a closed-form expression the return value must
   equal after the loop exits. For `sum_to`, this is `n*(n+1)/2`.
3. **`// @invariant: EXPR`** — a comment in the BAML source that
   provides the loop invariant. Emitted by the LLM along with the
   BAML code.

### How extraction works

Parses the BAML source with a regex-based mini-parser:

1. Strip line comments (respecting string literals — a `"https://"`
   in a URL isn't a comment).
2. Find `function Name(params) -> int { ... }`; match braces to
   extract the body.
3. Walk the body statement-by-statement: `let`s before the `while` are
   inits, the `while` condition, the assignments in the body, the
   `return` after the loop.
4. Parse each expression with the extended expression parser (arithmetic
   + comparison + logical — see `verify/loop_.rs::Parser`):

```
or_expr   = and_expr ('||' and_expr)*
and_expr  = not_expr ('&&' not_expr)*
not_expr  = '!' not_expr | cmp_expr
cmp_expr  = add_expr (('==' | '!=' | '<' | '<=' | '>' | '>=') add_expr)?
add_expr  = mul_expr (('+' | '-') mul_expr)*
mul_expr  = factor (('*' | '/') factor)*
factor    = '-' factor | primary
primary   = INT | IDENT | 'true' | 'false' | '(' or_expr ')'
```

Python-style keywords (`and`, `or`, `not`) are accepted interchangeably
with `&&`, `||`, `!` for convenience in invariant expressions.

### The proof

For each of the three obligations:

```rust
let solver = Solver::new(ctx);
solver.push();
solver.add(&pre);                      // or inv, or inv ∧ ¬cond
solver.assert(&obligation.not());       // the negated claim
let discharged = match solver.check() {
    Unsat => true,
    Sat   => { record_counterexample(solver.model()); false },
    Unknown => false,
};
solver.pop();
```

For substitution into the invariant (step 1 and step 2), we use
`z3::substitute`, which takes a Z3 expression and a list of
`(from, to)` pairs. The whole invariant is rewritten with each state
variable replaced by its updated expression — simultaneous, not
sequential, substitution. That's important for preservation: in
`s = s + i; i = i + 1`, the new `s` is `s + i` using the OLD `i`, not
the new one.

### Example trace: `sum_to`

**Python source:**

```python
def sum_to(n: int) -> int:
    s = 0
    i = 1
    while i <= n:
        s = s + i
        i = i + 1
    return s
```

**BAML candidate (LLM-generated):**

```baml
function SumTo(n: int) -> int {
    let s = 0;
    let i = 1;
    // @invariant: s == (i - 1) * i / 2 && i >= 1 && i <= n + 1
    while i <= n {
        s = s + i;
        i = i + 1;
    }
    return s;
}
```

**User inputs:**

```
--pre "n >= 0"
--spec "n * (n + 1) / 2"
```

**Obligation 1 — Initialization:**

```
pre  ≡ n ≥ 0
inits: s = 0, i = 1

Claim: (n ≥ 0 ∧ s = 0 ∧ i = 1) ⇒ Inv(s, i, n)
       ≡ (n ≥ 0) ⇒ (0 == 0·1/2 ∧ 1 ≥ 1 ∧ 1 ≤ n+1)
```

Z3 verifies trivially. `unsat` on the negation. ✓

**Obligation 2 — Preservation:**

```
Claim: Inv(s, i, n) ∧ (i ≤ n) ⇒ Inv(s + i, i + 1, n)
       ≡ (s = (i-1)·i/2 ∧ 1 ≤ i ≤ n+1) ∧ (i ≤ n)
         ⇒ (s + i = i·(i+1)/2 ∧ 1 ≤ i+1 ≤ n+1)

From invariant: s = (i-1)·i/2. So:
     s + i = (i-1)·i/2 + i
           = (i² - i + 2i) / 2
           = (i² + i) / 2
           = i·(i+1) / 2    ✓

Bounds: i+1 ≥ 2 ≥ 1, i+1 ≤ n+1 iff i ≤ n, which we have from cond.   ✓
```

Z3 handles the algebra automatically. `unsat`. ✓

**Obligation 3 — Post-condition:**

```
Claim: Inv(s, i, n) ∧ ¬(i ≤ n) ⇒ (s == n·(n+1)/2)

From ¬(i ≤ n): i > n, combined with invariant i ≤ n+1: so i = n+1.
Then s = (i-1)·i/2 = n·(n+1)/2.    ✓
```

`unsat`. ✓

All three discharged → `proven_equivalent`. The BAML is verified to
compute `sum(1..n)` for every `n ≥ 0`, a universal claim covering
2⁶³ non-negative integers that no testing could achieve.

### Negative tests

The verifier isn't a rubber-stamp — it catches real bugs:

| Injected fault | Which obligation fails | Counterexample |
|---|---|---|
| Invariant missing `i ≤ n+1` clause | Post | `n = -4, i = 3, s = 3` |
| Body changed to `s = s + i + 1` | Preservation | `n = 1, i = 1, s = 0` |
| Pre-condition weakened to `true` | Init (when `n < 0`) | `n = -1` |

Each failure comes with a concrete counterexample telling you exactly
which state triple breaks the obligation.

---

## 6. Mode: `http` (runtime)

Prove `∀ inputs. Python and BAML construct the byte-identical outgoing
HTTP request`. Works for any Python that goes through `http.client`.

### The runtime approach

To get Python's request bytes without making a network call, we spawn a
Python subprocess with a monkey-patched `http.client`:

```python
import ssl, json, importlib.util
import http.client as _hc

_captured = {}
_orig_request = _hc.HTTPSConnection.request

def _req(self, method, url, body=None, headers=None, *a, **kw):
    _captured['method']  = method
    _captured['url']     = 'https://' + _captured.get('host', '') + url
    _captured['headers'] = dict(headers) if headers else {}
    _captured['body']    = body if isinstance(body, str) else body.decode()
    raise SystemExit(0)

_hc.HTTPSConnection.request = _req

# Import user's module, call target function with SENTINEL
spec = importlib.util.spec_from_file_location('_usermod', '<PATH>')
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
try:
    getattr(mod, '<FUNC>')('<SENTINEL>')
except SystemExit:
    pass

print(json.dumps(_captured))
```

The wrapper halts the Python process via `SystemExit` at the exact
moment `conn.request()` is called. The HTTP body never reaches the
socket. The environment variable `OPENAI_API_KEY` is set to a known
dummy value before import so `os.environ.get("OPENAI_API_KEY", "")` at
module-load time produces something predictable (and equal on the BAML
side, which we also feed the dummy).

### What the BAML side does

Invoke BAML's compiler-synthesized helper for LLM functions:

```bash
baml-cli run --from <baml_dir> --function <Fn>$build_request \
    --json-args '{"<param>": "<SENTINEL>"}' --output json
```

BAML emits a `$build_request` helper for every `function` with a
`client<llm>` block. It returns the rendered `baml.http.Request`
structure (method, URL, headers, body) that the LLM function would
send, without actually sending it.

After this step, both sides have a `RawRequest { method, url, headers,
body }` with the SENTINEL embedded in the body at one position. The
remaining steps are normalization, partitioning, and the Z3 proof —
common to both HTTP modes and detailed in sections 8–9.

### Coverage

**Catches**: any library whose sync codepath eventually calls
`http.client.HTTPSConnection.request`. Raw `http.client`,
`urllib.request`, `urllib3`, and (via `urllib3`) `requests`.

**Misses**: libraries that skip `http.client`. Notably:

- `httpx` (sync) uses `httpcore` → `socket` + `ssl.wrap_socket` directly
- The current `openai` and `anthropic` SDKs use `httpx` → bypass
  `http.client`
- Async libraries (`aiohttp`, `httpx async`, `openai.AsyncOpenAI`) use
  `ssl.SSLObject` instead of `SSLSocket`

A future layer at `ssl.SSLSocket.sendall` would catch most sync code in
one patch. An `ssl.SSLObject` patch would close the async gap. Both are
mechanical extensions of `verify/http.rs`.

### Safety

The subprocess is bounded:

- `raise SystemExit(0)` before any network byte leaves the process
- We pass a dummy API key in the env, so even if the request *did*
  escape the sandbox, it wouldn't authenticate with any real service
- Rust parent waits with a 30s timeout, reaps the child regardless

The runtime mode is "executing Python for the minimum time required to
observe its request template." Not pure static, but also not "we ran
your code and made an LLM call."

---

## 7. Mode: `http_static` (AST-only)

Same proof claim as `http`, but without executing Python. Uses per-SDK
hard-coded contracts to derive the outgoing request from the AST.

### The insight

LLM SDKs are thin wrappers. `openai.OpenAI(...).chat.completions.create(**kw)`
serializes `kw` to JSON and POSTs to a known endpoint. Given the SDK
contract and the kwargs (extracted from the AST), we can reconstruct
the wire-level request without running anything.

### The SDK contract registry

| # | SDK name | Call pattern (AST) | Endpoint | Auth header |
|---|---|---|---|---|
| 1 | `openai` | `<x>.chat.completions.create(**kw)` | `api.openai.com/v1/chat/completions` | `authorization: Bearer <k>` |
| 2 | `anthropic` | `<x>.messages.create(**kw)` | `api.anthropic.com/v1/messages` | `x-api-key: <k>` + `anthropic-version` |
| 3 | `litellm/openai` | `litellm.completion(model="openai/...", **kw)` | routes to openai contract (model prefix stripped) | Bearer |
| 4 | `litellm/anthropic` | `litellm.completion(model="anthropic/...", **kw)` | routes to anthropic contract (model prefix stripped) | x-api-key |

Each contract is a function `try_extract_<name>(func_body, params) ->
Option<ExtractedRequest>` that walks the AST for its own call shape.
The first one that matches wins; the dispatch order is the table
above.

Adding a new openai-compatible provider (Groq, Together, Mistral,
Perplexity, Fireworks) is ~50 lines — the call shape is identical;
only the endpoint URL changes.

### The `BodyNode` tree

The AST walker produces a `BodyNode` tree for the SDK call's kwargs:

```rust
enum BodyNode {
    Literal(serde_json::Value),          // any JSON scalar or nested literal
    Param(String),                        // named reference to a function parameter
    Array(Vec<BodyNode>),
    Object(Vec<(String, BodyNode)>),
    StringTemplate(Vec<StringPart>),      // f-strings + `+` chains
}

enum StringPart {
    Literal(String),
    Param(String),
}
```

**Literals**: int, float, bool, string, None/null, and arbitrarily
nested structures.

**Parameter references**: exactly the identifiers we declared as
function parameters. Other identifiers are rejected — `model=get_model()`
fails extraction because `get_model` is neither a parameter nor a
literal.

**String templates**: one string position that contains a mix of fixed
text and parameter interpolations. Produced for f-strings like
`f"Topic: {topic}\nText: {text}"` and for `+` chains like `"Prefix " +
topic + " suffix"`.

### Canonical JSON rendering

The BodyNode tree is serialized to a canonical JSON string matching
Python's `json.dumps(obj, sort_keys=True, separators=(",", ":"))`:

- Object keys sorted lexicographically
- No whitespace (`,` and `:` only)
- JSON string escapes applied (newlines → `\n`, quotes → `\"`, etc.)
- `Param(name)` substituted with `name`'s sentinel
- `StringTemplate([parts])` assembles into a single JSON string by
  concatenating literals with the sentinel(s), then JSON-encoding the
  whole thing

### What gets rejected

Any kwarg whose value isn't a literal or a parameter reference:

```python
client.chat.completions.create(
    model=get_model(),              # not a literal — rejected
    messages=build_messages(),      # not a literal — rejected
    temperature=random.random(),    # not a literal — rejected
)
```

The Python is still transpileable in principle, but a static model
can't guarantee what bytes actually go out without running these
helpers. Use `http` (runtime) mode instead.

Conversion flags (`{name!r}`, `{name!s}`) and format specs (`{name:>20}`)
in f-strings are also rejected — they'd need Python's string-formatting
semantics modeled symbolically.

### When to use it

The preferred mode for any Python that uses `openai`, `anthropic`, or
`litellm`. Pure static guarantee. No subprocess overhead. Handles async
code (the AST doesn't care whether the SDK is sync or async).

If the SDK isn't in the registry, use `http` (runtime) instead — or
write a new contract, which is mechanical (~150 lines).

---

## 8. HTTP proof core: sentinel partitioning

Both `http` and `http_static` converge on this. Given two normalized
requests (method, URL, headers, body), prove equivalence over all
possible input values.

### The core claim

For single-param case:

```
∀ text ∈ String. py_render(text) == baml_render(text)
```

For multi-param:

```
∀ p1, p2, ..., pn ∈ Stringⁿ. py_render(p1, ..., pn) == baml_render(p1, ..., pn)
```

Each parameter gets a unique sentinel string (e.g.
`xSNTNL000PLACEHLDRx`, `xSNTNL001PLACEHLDRx`, ...). Both sides
render their request with the sentinels in place of actual input
values.

### The four-step proof

**Step 1 — Input-independent parts must match byte-for-byte.**

Method, URL, and required headers don't depend on input values. If
they differ between Python and BAML, no input assignment can fix them.
Short-circuit with a specific verdict (`method_mismatch`,
`url_mismatch`, `header_mismatch:<name>`).

Required headers per SDK:

- OpenAI/LiteLLM: `content-type`, `authorization`
- Anthropic: `content-type`, `x-api-key`, `anthropic-version`

Metadata headers are intentionally ignored (see §9 and §12).

**Step 2 — Partition bodies at each sentinel.**

Each sentinel must appear exactly once in each body. Walk left-to-right,
split on sentinel positions:

```
body = "prefix " + p1_sentinel + " middle " + p2_sentinel + " suffix"

slots = [
    Fixed("prefix "),
    Param("p1"),
    Fixed(" middle "),
    Param("p2"),
    Fixed(" suffix"),
]
```

If Python and BAML produce different slot shapes (e.g. params in
different positions), Z3 will reject in step 4. If a sentinel doesn't
appear or appears multiple times in one side, we fail with
`python_sentinel_count` or `baml_sentinel_count`.

**Step 3 — Build Z3 Concat expressions on both sides.**

One fresh `z3::String` variable per parameter. Each slot becomes either
a string literal (Fixed) or the variable (Param):

```rust
let text = String::new_const(ctx, "text")  // per-param free variable
let py_expr = Concat(
    StringVal(py_prefix_bytes),
    text,
    StringVal(py_middle_bytes),
    // ... more params ...
    StringVal(py_suffix_bytes),
)
let baml_expr = Concat(
    StringVal(baml_prefix_bytes),
    text,                          // SAME variable
    StringVal(baml_middle_bytes),
    // ...
    StringVal(baml_suffix_bytes),
)
```

The free variables are **shared** across both expressions. That's what
makes this a proof about "all possible param values" rather than two
unrelated expressions — Z3's `text` is one free variable that both
sides refer to.

**Step 4 — Assert the negation, check sat.**

```rust
solver.assert(&py_expr._eq(&baml_expr).not());
solver.check()
```

`unsat` → no assignment makes them differ → proven equivalent.
`sat` → Z3 hands back a concrete counterexample model; we read each
param's value and report it.

### Why this works

Z3's theory of strings treats `Concat` as associative as an axiom. So
if all the literal slabs match byte-for-byte and the param positions
align, the `Concat` expressions are proven equal for every assignment
to the free variables — trivially.

If a literal slab differs, Z3 finds the smallest counterexample
quickly (usually empty strings for all free variables work, unless
the mismatch is only reachable for specific param values).

If a param position differs (e.g. Python puts `p1` then `p2`; BAML
puts `p2` then `p1`), Z3 finds a counterexample like `p1 = "a", p2 =
"b"` — assignments that make the two concatenations different specific
strings.

---

## 9. Normalization — making both sides comparable

Before the Z3 proof, both Python and BAML requests go through three
normalizations. Skipping any of these would cause `unsat` to fail for
stupid-but-correct reasons (equivalent JSON with different formatting).

### 9.1 Header key case-folding

HTTP headers are case-insensitive per RFC. Python's `http.client`
preserves input case (`Content-Type`); BAML emits all-lowercase
(`content-type`). Both sides' headers are lowercased before comparison.

### 9.2 OpenAI's structured-content unwrap

OpenAI (and Anthropic) accepts two forms for message content:

```json
// Plain form — what SDKs write
"content": "Classify the sentiment..."

// Structured form — what BAML emits
"content": [{"type": "text", "text": "Classify the sentiment..."}]
```

Both produce identical LLM responses. BAML uses the structured form
consistently; Python SDKs use plain. The normalizer unwraps the
structured form to plain whenever the array has exactly one `text`-type
element. Applied to:

- Each `messages[i].content` field
- Anthropic's top-level `system` field (same shape)

Multi-modal content (images, files, audio) has arrays with multiple
parts or non-text types and is preserved as-is.

### 9.3 Canonical JSON

Both sides get re-serialized with `sort_keys=True` and
`separators=(",", ":")`, matching Python's `json.dumps` in its most
deterministic form. This eliminates:

- Key-order drift (openai inserts kwargs in source order; BAML has its
  own ordering)
- Whitespace drift (BAML sometimes emits spaces after colons)
- Number formatting (e.g., `0` vs `0.0` stays different because they're
  different JSON types, but `1e2` vs `100.0` is handled)

Canonical form is enforced recursively — nested objects inside arrays
inside objects all get sorted and compacted.

---

## 10. Multi-parameter proofs

All five modes support multi-parameter functions, but loop mode has
special structure and HTTP modes use sentinel partitioning as just
described. The arithmetic and string modes handle multi-param trivially
(one free Z3 variable per parameter).

### Single-param vs multi-param (HTTP modes)

**Single-param single-slot**: the body has SENTINEL once.

```
body = ... + SENTINEL + ...
slots = [Fixed(prefix), Param("text"), Fixed(suffix)]
```

**Multi-param independent slots**: both params appear separately.

```python
messages=[
    {"role": "user", "content": topic},
    {"role": "user", "content": text},
]
```

Two Object entries in BodyNode, each `Param("topic")` / `Param("text")`.
Canonicalized body has both sentinels at distinct positions. Partition
walks left-to-right, producing a slot sequence with two Param slots.

Note: this specific pattern doesn't work with BAML's prompt-block model
(adjacent same-role markers collapse). The more realistic multi-param
case is interleaved:

**Multi-param interleaved**: both params in the same message content.

```python
messages=[
    {"role": "system", "content": "Classify..."},
    {"role": "user", "content": f"Topic: {topic}\nText: {text}"},
]
```

The f-string maps to `BodyNode::StringTemplate([Literal("Topic: "),
Param("topic"), Literal("\nText: "), Param("text")])`. After canonical
JSON with sentinels, one string position contains both sentinels:

```
..."content":"Topic: xSNTNL000PLACEHLDRx\nText: xSNTNL001PLACEHLDRx"...
```

Partition produces:

```
slots = [
    Fixed(".../\"content\":\"Topic: "),
    Param("topic"),
    Fixed("\\nText: "),
    Param("text"),
    Fixed("\",\"role\":\"user\"..."),
]
```

BAML side with `Topic: {{ topic }}\nText: {{ text }}` produces the same
slot sequence. Z3 proves equivalence over `(topic, text) ∈ String ×
String`.

If BAML's template were swapped (`Topic: {{ text }}\nText: {{ topic
}}`), the slot sequences would assign the same byte positions to
different params. Z3 finds a counterexample like `topic = "a", text =
"b"` where the two renderings differ.

### Claims we don't attempt

- **Param appears zero times**: reported as `python_sentinel_count`.
  A param that doesn't show up in the body has no effect on the
  request, so the proof would be vacuous.
- **Param appears more than once**: also rejected. Multiple occurrences
  require a different proof structure (one free variable, multiple
  positions — needs the string regex fragment). Doable, not implemented.

---

## 11. Verdict taxonomy

Every candidate attempt ends with exactly one verdict. The full
vocabulary, grouped by the stage that produced it:

### Candidate-extraction verdicts

- `"llm_error"` — the `claude` subprocess failed to produce a response
- `"no_baml_block"` — response had no ` ```baml ... ``` ` fence
- `"compile_tool_error"` — couldn't spawn `baml-cli`

### Compile-check verdicts

- `"compile_failed"` — `baml-cli run --list` returned non-zero; the
  candidate doesn't parse or typecheck. `compile_output` in the log
  has the diagnostics.

### Parse-error verdicts (all modes)

- `"parse_error_python"` — Python AST walker hit an unsupported node
- `"parse_error_baml"` — BAML mini-parser hit unexpected syntax
- `"baml_parse_error"` — structural extraction (loop body) failed
- `"param_mismatch"` — Python and BAML parameter lists don't line up

### Arithmetic + string mode verdicts

- `"counterexample"` — SMT returned `sat`; report includes the concrete
  values Z3 found
- `"proven_equivalent"` — SMT returned `unsat`; the accepted verdict
- `"unknown"` — the solver timed out or gave up

### Loop mode verdicts

- `"no_invariant_comment"` — BAML missing `// @invariant: <expr>`
- `"no_spec"` — loop mode invoked without `--spec`
- `"invariant_parse_error"` — the `@invariant` expression didn't parse
  as a boolean
- `"pre_parse_error"` / `"spec_parse_error"` — `--pre` / `--spec` flags
  didn't parse
- `"init_failed"` — initialization obligation returned `sat`; the
  invariant doesn't hold at loop entry
- `"preservation_failed"` — preservation obligation returned `sat`;
  one body iteration breaks the invariant
- `"post_condition_failed"` — post-condition obligation returned
  `sat`; invariant + loop-exit doesn't imply the spec

### HTTP mode verdicts

- `"http_mode_param_count"` (runtime) — expected exactly one `str`
  parameter; got 0 or 2+
- `"http_static_param_count"` (static) — expected at least one parameter
- `"python_render_failed"` (runtime) — the monkey-patched subprocess
  exited non-zero or produced no output
- `"baml_build_request_failed"` — BAML's `$build_request` errored
- `"py_normalize_failed"` / `"baml_normalize_failed"` — a captured
  request couldn't be canonicalized (bad JSON body, unexpected shape)
- `"method_mismatch"` / `"url_mismatch"` / `"header_mismatch:<name>"`
- `"python_sentinel_count"` / `"baml_sentinel_count"` — the sentinel
  appears 0 or 2+ times on one side
- `"python_ast_pattern_not_found"` (static only) — no recognized SDK
  contract matched the AST

### Accept verdict (all modes)

- `"proven_equivalent"` — **the only verdict that causes the CLI to
  exit 0 and write the output `.baml` file**

The run log (`--log <path>`) captures every candidate's verdict plus
whatever structured data the verifier produced: Z3 expression strings,
counterexample models, per-obligation outcomes.

---

## 12. What we don't prove

Tower is deliberate about its proof scope. These things are
out-of-scope and/or intentionally ignored:

### 12.1 Metadata HTTP headers

`User-Agent`, `X-Stainless-*`, `OpenAI-Organization`, `Accept-Encoding`,
`Host` — SDK-injected telemetry and housekeeping. They don't affect the
LLM response, BAML doesn't emit them, we'd never reach `unsat` if we
required equality. The normalizer only compares `content-type` +
`authorization` (openai, litellm) or `content-type` + `x-api-key` +
`anthropic-version` (anthropic).

### 12.2 SDK feature drift

If openai adds a new required header in a future SDK version,
`http_static`'s contract goes stale. We wouldn't notice until a real
request fails auth. `http` mode wouldn't have this issue — it observes
what the SDK actually sent. Running both modes against the same fixture
is the intended safety-net pattern.

### 12.3 SDK features we haven't modeled

No static-mode support for:

- Streaming (`stream=True`) — changes request body slightly and response
  handling significantly
- Tool use (`tools=[...]`) — adds tool schema to the body; another
  kwarg translation rule
- Structured outputs (`response_format={...}`) — same
- Custom base URLs (`openai.OpenAI(base_url="...")`) — we hard-code
  the openai endpoint; base-URL overrides would need to be read out
  of the AST
- Dynamic kwargs — any value that isn't a literal or a param reference

Each is an additive extension. The current contracts cover the
sentiment-classifier shape and similar request-oriented code perfectly.

### 12.4 Runtime-mode gaps

- **HTTP/2 clients**: `httpx` with HTTP/2 via `hyper-h2` uses frame
  multiplexing, not `http.client`. Patch doesn't fire.
- **`aiohttp` / async libraries**: go through `ssl.SSLObject`, not
  `SSLSocket`. Patch doesn't fire.
- **`pycurl` / libcurl-based**: bypasses stdlib TLS entirely.
  Untouchable from Python monkey-patching.

A future `ssl.SSLSocket.sendall` patch would close (1). An
`ssl.SSLObject.write` patch would close (2). Both are additive.

### 12.5 Loop mode limits

- **Nested loops**: supported in principle but the current extractor
  only handles one `while` per function body.
- **`break` / `continue`**: not modeled.
- **Mutual recursion / function calls inside the loop**: would need
  inlining or a general function-call axiom.
- **Floats in the state**: integer theory only.

### 12.6 Arithmetic mode: no division, no conditionals

Division could be added (Z3 has integer division). Conditional `if/else`
returning different values could use Z3's ITE. Both are small extensions
that haven't been needed for the examples so far.

### 12.7 String mode: no methods

No `.format()`, `.join()`, `.upper()`, `.replace()`, `.strip()` —
support would require modeling string operations that Z3's theory of
strings doesn't decide for in general.

---

## 13. Extending tower

### Adding a new verification mode

The code changes, in order:

1. Add a `Mode2::<Name>` variant in `src/main.rs`.
2. Add a task-template string in `src/prompts.rs`
   (e.g. `<NAME>_TASK`).
3. Add a module `src/verify/<name>.rs` exposing
   `pub fn prove(...) -> Result<(bool, VerifyResult)>`.
4. Register in `src/verify/mod.rs`.
5. Wire dispatch in `src/main.rs::run_verifier` and
   `main.rs::main` (task selection).
6. Add CLI flag plumbing if the mode takes extra inputs (like loop's
   `--pre` / `--spec`).

Then:

7. Teach `city/src/classify.rs` to recognize the mode's Python shape
   (optional — city can still call the mode via explicit routing).
8. Add a test fixture in `tower_of_baml/tests/sample_codebase/`.

### Adding a new SDK contract (http_static)

See `try_extract_openai` in `src/verify/http_static.rs` as the
template. For an openai-compatible provider (Groq, Together, Mistral,
etc.), the delta is tiny:

```rust
fn try_extract_groq(body: &[Stmt], params: &[String]) -> Result<Option<ExtractedRequest>> {
    let Some(call) = find_call_with_attr_chain(body, &["chat", "completions", "create"]) else {
        return Ok(None);
    };
    // Disambiguation heuristic (type annotation or parent Groq() call)
    if !looks_like_groq_client(call, body) {
        return Ok(None);
    }
    let kwargs_node = kwargs_to_body_node(&call.keywords, params)?;
    let mut headers = BTreeMap::new();
    headers.insert("content-type".into(), "application/json".into());
    headers.insert("authorization".into(), format!("Bearer {}", DUMMY_KEY));
    Ok(Some(ExtractedRequest {
        sdk_name: "groq",
        method: "POST".into(),
        url: "https://api.groq.com/openai/v1/chat/completions".into(),
        headers,
        body: kwargs_node,
    }))
}
```

Register in `try_extract_any`, add a fixture, run the rigor matrix.
Total: ~150 lines, maybe less for OpenAI-compatible shapes.

### The rigor matrix

Every new verifier should come with at least:

- **One positive case**: a real Python file + a hand-written BAML that
  should pass with `proven_equivalent`.
- **Three negative cases**: same Python, three BAML variants each with
  a single-bit mutation (wrong model, wrong temperature, wrong prompt
  text, etc.). Each should return `counterexample`.
- **One invariant case**: Python with an import-time side effect
  (for static modes: write a file at module load time). The verifier
  should not execute it; the file should not exist after the run.

Use `--candidate <path>` to run the verifier against hand-crafted
BAML without invoking the LLM. That's the fast iteration loop for
debugging.

---

## 14. Appendix A — Worked examples per mode

One full trace per mode. Each starts with the Python source, shows the
extracted Z3 formula, and ends with the Z3 verdict.

### A.1 Arithmetic

**Python:** `def add(x: int, y: int) -> int: return x + y`

**BAML:** `function Add(x: int, y: int) -> int { return x + y; }`

**Extraction:**

- Python: `x + y` → `Int::add(ctx, &[&x_var, &y_var])`
- BAML: `x + y` → same

**Z3:**

```
(declare-const x Int)
(declare-const y Int)
(assert (not (= (+ x y) (+ x y))))
(check-sat)
; unsat
```

**Verdict:** `proven_equivalent`. Takes ~0.5ms.

### A.2 String

**Python:** `def build_url(host: str, path: str, token: str) -> str: return "https://" + host + path + "?token=" + token`

**BAML:** `function BuildUrl(host: string, path: string, token: string) -> string { return "https://" + host + path + "?token=" + token; }`

**Extraction:**

- Python: `Concat(Concat(Concat(Concat("https://", host), path), "?token="), token)` — left-associated
- BAML: `Concat("https://", host, path, "?token=", token)` — flat

**Z3:**

Z3 string theory treats `Concat` as associative as an axiom. Both
expressions are provably equal without any canonicalization. `unsat`.

**Verdict:** `proven_equivalent`.

### A.3 Loop

Full trace already covered in §5 using `sum_to`. Three Hoare
obligations, all `unsat`, verdict `proven_equivalent`.

### A.4 HTTP (runtime)

**Python** — `classify.py` using raw `http.client`:

```python
def classify(text: str) -> str:
    conn = http.client.HTTPSConnection("api.openai.com")
    conn.request(
        "POST", "/v1/chat/completions",
        json.dumps({"model": "gpt-4o-mini", "temperature": 0.0,
                    "messages": [
                        {"role": "system", "content": "Classify..."},
                        {"role": "user", "content": text}]}),
        {"Content-Type": "application/json",
         "Authorization": f"Bearer {API_KEY}"},
    )
    ...
```

**Python-side render** (monkey-patched subprocess with
`SENTINEL = "xSENTINELTEXTPLACEHOLDER7f3a2ex"` for `text`):

```
method = "POST"
url    = "https://api.openai.com/v1/chat/completions"
headers = {
    "Content-Type":  "application/json",
    "Authorization": "Bearer xDUMMYAPIKEYFORVERIFICATIONx",
}
body = '{"model": "gpt-4o-mini", "temperature": 0.0, "messages": [{"role": "system", "content": "Classify..."}, {"role": "user", "content": "xSENTINELTEXTPLACEHOLDER7f3a2ex"}]}'
```

**BAML** — `classify.baml` with role markers:

```baml
client<llm> GPT { provider openai options { model "gpt-4o-mini" temperature 0.0 api_key env.OPENAI_API_KEY } }
function Classify(text: string) -> string {
    client GPT
    prompt #"
        {{ _.role("system") }}
        Classify...
        {{ _.role("user") }}
        {{ text }}
    "#
}
```

**BAML-side render** (`baml-cli run --function Classify$build_request
--json-args '{"text":"xSENTINELTEXTPLACEHOLDER7f3a2ex"}' --output json`):

```
method = "POST"
url    = "https://api.openai.com/v1/chat/completions"
headers = {
    "content-type":  "application/json",
    "authorization": "Bearer xDUMMYAPIKEYFORVERIFICATIONx",
}
body = '{"messages":[{"role":"system","content":[{"type":"text","text":"Classify..."}]},{"role":"user","content":[{"type":"text","text":"xSENTINELTEXTPLACEHOLDER7f3a2ex"}]}],"model":"gpt-4o-mini","temperature":0.0}'
```

**Normalize both:** lowercase headers, unwrap structured content
arrays, sort JSON keys. Both bodies become:

```
{"messages":[{"content":"Classify...","role":"system"},{"content":"xSENTINELTEXTPLACEHOLDER7f3a2ex","role":"user"}],"model":"gpt-4o-mini","temperature":0.0}
```

Identical.

**Partition at SENTINEL:**

```
py_prefix  = {"messages":[{"content":"Classify...","role":"system"},{"content":"
py_suffix  = ","role":"user"}],"model":"gpt-4o-mini","temperature":0.0}
baml_prefix = (same)
baml_suffix = (same)
```

**Z3:**

```
(declare-const text String)
(assert (not (= (str.++ py_prefix text py_suffix)
                (str.++ baml_prefix text baml_suffix))))
(check-sat)
; unsat
```

**Verdict:** `proven_equivalent`.

### A.5 HTTP static

**Python** — `classify_sdk.py` using the openai SDK:

```python
def classify(text: str) -> str:
    response = client.chat.completions.create(
        model="gpt-4o-mini",
        temperature=0.0,
        messages=[
            {"role": "system", "content": "Classify..."},
            {"role": "user", "content": text},
        ],
    )
    return response.choices[0].message.content.strip().lower()
```

**Extraction:** `try_extract_openai` finds `.chat.completions.create`
chain. Extracts kwargs as:

```
BodyNode::Object([
    ("model",       Literal("gpt-4o-mini")),
    ("temperature", Literal(0.0)),
    ("messages",    Array([
        Object([("role", Literal("system")), ("content", Literal("Classify..."))]),
        Object([("role", Literal("user")),   ("content", Param("text"))]),
    ])),
])
```

Contract says: URL `https://api.openai.com/v1/chat/completions`,
headers `content-type` + `authorization: Bearer <dummy>`.

**Canonicalize** with `sentinels = {"text": "xSNTNL000PLACEHLDRx"}`:

```
{"messages":[{"content":"Classify...","role":"system"},{"content":"xSNTNL000PLACEHLDRx","role":"user"}],"model":"gpt-4o-mini","temperature":0.0}
```

**BAML render and normalize**: same as A.4 but using the new sentinel
format. Byte-identical to the Python side.

**Z3:**

```
(declare-const text String)
(assert (not (= (str.++ py_prefix text py_suffix)
                (str.++ baml_prefix text baml_suffix))))
(check-sat)
; unsat
```

**Verdict:** `proven_equivalent`.

**Invariant check:** during this entire run, the user's Python module
was never imported or executed — we only parsed its AST. A file
`classify_sdk.py` that writes `/tmp/marker` at import time would not
produce the marker.

### A.6 HTTP static — multi-param with f-string

**Python** — two parameters in an f-string inside one message:

```python
def classify_topic_text(topic: str, text: str) -> str:
    response = client.chat.completions.create(
        model="gpt-4o-mini",
        temperature=0.0,
        messages=[
            {"role": "system", "content": "Classify..."},
            {"role": "user", "content": f"Topic: {topic}\nText: {text}"},
        ],
    )
    ...
```

**Extraction:** the f-string becomes:

```
BodyNode::StringTemplate([
    StringPart::Literal("Topic: "),
    StringPart::Param("topic"),
    StringPart::Literal("\nText: "),
    StringPart::Param("text"),
])
```

**Canonicalize** with `sentinels = {"topic": "xSNTNL000PLACEHLDRx",
"text": "xSNTNL001PLACEHLDRx"}`:

```
..."content":"Topic: xSNTNL000PLACEHLDRx\nText: xSNTNL001PLACEHLDRx","role":"user"...
```

**BAML** with a matching template `Topic: {{ topic }}\nText: {{ text }}`
renders to the same body.

**Partition** produces identical slot sequences on both sides:

```
[Fixed(prefix), Param("topic"), Fixed("\\nText: "), Param("text"), Fixed(suffix)]
```

**Z3:**

```
(declare-const topic String)
(declare-const text  String)
(assert (not (= (str.++ p0 topic p1 text p2)
                (str.++ p0 topic p1 text p2))))
(check-sat)
; unsat
```

**Verdict:** `proven_equivalent`. The claim proven: for every
`(topic, text) ∈ String × String`, both implementations build the
byte-identical outgoing request.

---

## Summary

The five verification modes share one pattern:

1. Extract a formal representation of both sides.
2. Encode equivalence as a Z3 constraint.
3. Assert the negation.
4. `unsat` = proven for all inputs; `sat` = counterexample.

What varies is the extraction strategy and the SMT theory:

| Mode | Extraction | Theory |
|---|---|---|
| `arithmetic` | AST → Z3 integer expression | linear integer arithmetic |
| `string` | AST → Z3 string expression | theory of strings |
| `loop` | AST → three Hoare triples | int + bool + quantifiers |
| `http` | Python subprocess captures → normalized bytes | theory of strings (sentinel-partitioned) |
| `http_static` | AST → SDK contract → canonical JSON | theory of strings (same) |

The `http_static` mode is the most sophisticated of the five because
it has to model SDK wire formats in a registry (one contract per SDK).
But it's also the most genuinely novel — there's no easier way to
statically prove a Python+SDK ↔ BAML equivalence without either this
per-contract modeling or a full Python execution.

What the tool buys you in practice:

- **Arithmetic**: refactor algebraic expressions with confidence; the
  proof tolerates associativity, commutativity, distribution.
- **String**: refactor string-building code with confidence; associative.
- **Loop**: trust that a hand-translated or LLM-generated loop
  implementation matches the closed-form spec on every input.
- **HTTP**: migrate agentic Python to BAML with proof that the
  outgoing API request doesn't change — the LLM sees the same bytes
  on every input.

The proof artifacts (per-candidate verdict + counterexample models
when they exist) are stable machine-readable JSON. Downstream tooling
(city's batch orchestrator; human reviewers reading a report) can rely
on them without re-parsing tower's output.

Every mode's proof completes in under 50ms on representative inputs.
The LLM call and the BAML compile step dominate tower's wall time;
Z3 is effectively free once the formulas are constructed.
