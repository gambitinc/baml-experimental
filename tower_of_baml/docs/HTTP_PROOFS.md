# HTTP Request Proofs in Tower

> **Audience:** Anyone extending tower's HTTP verification, debugging a
> failing proof, or adding a new SDK contract. Assumes familiarity with
> `tower_of_baml/docs/ARCHITECTURE.md` (which covers the other three
> verification modes) and with Z3 at the level of "asserts a constraint,
> checks sat/unsat."
>
> **Scope:** The two HTTP verification modes in tower — `http` (runtime)
> and `http_static` (pure AST). Both answer the same question, with
> different trade-offs.

---

## 1. The problem we're solving

A typical BAML adoption story: "I have Python code that calls an LLM via
an SDK. I want to migrate to BAML so I get typed responses, retries, and
schema enforcement. How do I know my BAML doesn't silently change what
the LLM sees?"

The risk is subtle. The Python and BAML functions could both compile,
both run, both look correct in isolation — and still send measurably
different prompts to the LLM. Two implementations that sent `"Classify
this sentiment"` versus `"Classify the sentiment"` would produce
sometimes-identical responses and sometimes-divergent ones, and you'd
debug this for a week before noticing the missing `the`.

Tower's HTTP modes let us formally prove this can't happen. Specifically,
the proof claim is:

> For every possible value of the function's inputs, the Python
> implementation and the BAML implementation construct the byte-identical
> outgoing HTTP request.

That's stronger than "the two agreed on 100 sample inputs." Stronger
than "the SDKs return the same value." It's: given any assignment to
the function parameters, both implementations build the same bytes, so
the shared LLM oracle sees the same prompt.

---

## 2. The key insight: requests are deterministic

LLM calls are famously nondeterministic. But *constructing the request*
that goes to the LLM is not. Given fixed function inputs, any modern
SDK deterministically serializes those inputs into a JSON body and
POSTs to a known endpoint. The randomness lives on the LLM's side of
the wire, not ours.

So if we can show:

- Python's request-building function is the same pure function as BAML's
  request-building function,

we've shown that the same LLM oracle receives the same input in both
cases. LLM response variance becomes a *shared* source of nondeterminism,
equally affecting both implementations. Functional equivalence up to
the shared oracle is exactly what we want.

Formally, let `π_py(inputs) → bytes` and `π_baml(inputs) → bytes` be
the two request-construction functions. We prove:

  `∀ inputs. π_py(inputs) == π_baml(inputs)`

once. The LLM call is `L: bytes → response`. For any inputs:

```
py_result  = L(π_py(inputs))
baml_result = L(π_baml(inputs))
```

Since `π_py(inputs) == π_baml(inputs)` by our proof, and `L` is a
function, `py_result` and `baml_result` are distributed identically.
The "up to shared oracle" caveat is irreducible but also benign: it
means our proof doesn't say "you'll get the same answer deterministically,"
it says "you'll get the same answer distribution."

---

## 3. Two verification modes

Tower ships two HTTP modes because the right tool depends on what the
Python source looks like.

| | `http` (runtime) | `http_static` (AST-only) |
|---|---|---|
| **Best for** | any Python that eventually hits `ssl.SSLSocket`/`http.client` | Python that uses a recognized SDK (openai, anthropic, litellm) |
| **Executes Python?** | yes, briefly (halts before network) | no |
| **Per-SDK code?** | none needed | ~150-200 lines per SDK |
| **Drift risk** | zero — always matches current SDK behavior | if SDK wire format changes without us noticing |
| **Setup cost** | Python env must import the user's module | Python env must parse, not run |
| **Proof purity** | "the code we ran produces these bytes" | "the AST pattern commits to these bytes by the SDK contract" |
| **Async support** | currently no (would need SSLObject patch) | yes (AST doesn't care about async) |

Both modes produce the same kind of proof — a `proven_equivalent`
verdict or a concrete `counterexample`. They differ only in *how they
obtain the Python-side rendered request*. From "here are the bytes
Python would send" onward, the proof is identical.

We recommend `http_static` when the Python uses a supported SDK.
Fewer moving parts, pure-static guarantee, no subprocess. Fall back to
`http` for anything else or for SDKs we haven't written contracts for
yet.

---

## 4. The common proof shape

Both modes produce, for each side, a normalized request:

```
RawRequest {
    method:  String    // e.g. "POST"
    url:     String    // e.g. "https://api.openai.com/v1/chat/completions"
    headers: BTreeMap  // lowercase keys
    body:    String    // canonical JSON, SENTINEL(s) at param slot(s)
}
```

With one or more **sentinels** marking where the function's parameters
appear in the body. The proof then runs in four steps:

### Step 1: Input-independent pieces must match byte-for-byte

The method, URL, and certain *required* headers (`content-type`,
`authorization` for openai/litellm; `x-api-key` + `anthropic-version`
for anthropic) don't depend on the function's input values. They're
determined purely by the source code. If these differ between Python
and BAML, no input assignment can ever fix them, so we short-circuit
with a `method_mismatch` / `url_mismatch` / `header_mismatch:<name>`
verdict.

Metadata headers (`User-Agent`, `X-Stainless-*`, `OpenAI-Organization`,
`Accept-Encoding`) are *not* in the required set. They're emitted by
the SDK for telemetry; BAML doesn't emit them; they don't affect the
LLM response. We deliberately exclude them from the equality check.

### Step 2: Partition bodies at sentinel(s)

Each parameter gets its own sentinel string (e.g.
`xSNTNL000PLACEHLDRx`, `xSNTNL001PLACEHLDRx`, ...). Each sentinel must
appear **exactly once** in each body. We walk both bodies, finding
each sentinel's byte position, and split them into alternating slabs:

```
body = "prefix " + p1_sentinel + " middle " + p2_sentinel + " suffix"
       ─────┬────             ─────┬────              ─────┬────
        Fixed                    Fixed                   Fixed
                  Param("p1")          Param("p2")
```

If Python produces `[Fixed, Param("p1"), Fixed, Param("p2"), Fixed]`
and BAML produces the same slot shape with different Fixed pieces, the
proof still proceeds (Z3 will find the counterexample in the differing
slab). If Python produces `[Fixed, Param("p1"), Fixed, Param("p2"),
Fixed]` and BAML produces `[Fixed, Param("p2"), Fixed, Param("p1"),
Fixed]` (params swapped), Z3 also finds a counterexample — a concrete
assignment where `p1 != p2` breaks equality.

### Step 3: Z3 Concat expressions

One fresh `z3::String` variable per parameter. Each slot becomes
either a string literal (Fixed) or the variable (Param):

```
py_expr  = Concat(
    StringVal(py_prefix_bytes),
    p1_var,
    StringVal(py_middle_bytes),
    p2_var,
    StringVal(py_suffix_bytes),
)
baml_expr = Concat(
    StringVal(baml_prefix_bytes),
    p1_var,                        // same var
    StringVal(baml_middle_bytes),
    p2_var,                        // same var
    StringVal(baml_suffix_bytes),
)
```

Note: the Param variables are *shared* across both expressions. That's
what makes this a proof about "all possible values of `p1, p2`" rather
than two unrelated expressions — Z3's `p1_var` is one free variable
that both sides refer to.

### Step 4: The negation trick

```
solver.assert(&py_expr._eq(&baml_expr).not());
solver.check()
```

If Z3 says `unsat`, no assignment to `p1_var, p2_var ∈ String` makes
`py_expr` and `baml_expr` unequal. Therefore they're equal for every
assignment. That's the proof.

If Z3 says `sat`, it hands back a concrete model — specific values for
`p1_var` and `p2_var` that make the two expressions differ. That's a
counterexample, reported in the verdict.

This technique (assert the negation, look for sat) is how every SMT-
based program verifier handles universal claims — Z3 can't directly
reason "∀ x. P(x)", but it can search for existence and return
"exhausted without finding any" as a proof of non-existence.

---

## 5. Runtime mode: `http`

Source file: `src/verify/http.rs`.

### 5.1 The Python-side render

To get Python's request bytes without making a network call, we spawn
a Python subprocess with a monkey-patched `http.client`:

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

Captured keys: `method`, `url`, `headers`, `body`. We serialize to JSON
on stdout, parent Rust process reads and parses.

### 5.2 What this mode catches vs misses

**Catches**: any library whose sync codepath eventually calls
`http.client.HTTPSConnection.request`. That includes raw `http.client`,
`urllib.request`, `urllib3`, and (via `urllib3`) `requests`.

**Misses**: libraries that skip `http.client`. Notably:
- `httpx` (sync) uses `httpcore` → `socket` + `ssl.wrap_socket` directly
- The current openai/anthropic SDKs use `httpx` → bypass `http.client`
- Async libraries (`aiohttp`, `httpx async`, `openai.AsyncOpenAI`) use
  `ssl.SSLObject` instead of `SSLSocket`

A future layer at `ssl.SSLSocket.sendall` would catch most sync code
in one patch. An `ssl.SSLObject` patch would close the async gap.

### 5.3 Safety

The subprocess is bounded:
- `raise SystemExit(0)` before any network byte leaves the process
- We pass a dummy API key in the env, so even if the request *did*
  escape, it wouldn't authenticate with any real service
- Rust parent waits with a 30s timeout, reaps the child regardless

The runtime mode can be thought of as "executing Python for the
minimum time required to observe its request template." Not pure
static, but also not "we ran your code and made an LLM call."

---

## 6. Static mode: `http_static`

Source file: `src/verify/http_static.rs`.

The static mode replaces the subprocess with AST walking. We never
import, never execute. We look at `<x>.chat.completions.create(...)`
(or equivalent) and derive the request from two inputs:

1. The kwargs passed to the call, extracted from the AST
2. A hard-coded **SDK contract** that says "this call produces a POST
   to this URL with these headers"

### 6.1 The SDK contract registry

Registered contracts, in dispatch order:

| # | SDK name | Call pattern | Endpoint | Auth header |
|---|---|---|---|---|
| 1 | openai | `<x>.chat.completions.create(**kw)` | `api.openai.com/v1/chat/completions` | `authorization: Bearer <k>` |
| 2 | anthropic | `<x>.messages.create(**kw)` | `api.anthropic.com/v1/messages` | `x-api-key: <k>` + `anthropic-version` |
| 3 | litellm/openai | `litellm.completion(model="openai/...", **kw)` | routes to openai contract | Bearer |
| 4 | litellm/anthropic | `litellm.completion(model="anthropic/...", **kw)` | routes to anthropic contract | x-api-key |

Each contract is a function `try_extract_<name>(func_body, params) ->
Option<ExtractedRequest>` that walks the AST looking for its own call
shape. The first one that matches wins. Order matters only to break
ties — each contract is meant to recognize a structurally distinct
pattern.

Adding a new provider with an OpenAI-compatible API is near-trivial:
add a `try_extract_groq` that matches `<groq_client>.chat.completions.create`
(same chain as openai) but hard-codes `https://api.groq.com/openai/v1/chat/completions`
as the URL. The body serialization is identical.

### 6.2 The BodyNode tree

The AST walker produces a `BodyNode` tree for the kwargs:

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

**Literals** (`Literal`): int, float, bool, string, None/null, and
arbitrarily nested structures of these.

**Parameter references** (`Param`): exactly the identifiers we
declared as function parameters. Other identifiers are rejected —
`model=get_model()` fails extraction with a clear error because
`get_model` is neither a parameter nor a literal.

**String templates** (`StringTemplate`): one string position that
contains a mix of fixed text and parameter interpolations. Produced
for f-strings like `f"Topic: {topic}\nText: {text}"` and for `+`
chains like `"Prefix " + topic + " suffix"`. Each part either adds
literal bytes or contributes the parameter's value.

### 6.3 Canonical JSON rendering

To compare against BAML, the BodyNode tree is serialized to a canonical
JSON string matching Python's `json.dumps(obj, sort_keys=True,
separators=(",", ":"))`:

- Object keys sorted lexicographically
- No whitespace (`,` and `:` only)
- JSON string escapes applied (newlines → `\n`, quotes → `\"`, etc.)
- `Param(name)` substituted with `name`'s sentinel
- `StringTemplate([parts])` assembles into a single JSON string by
  concatenating literals with the sentinel(s) for params, then JSON-
  encoding the whole thing

The resulting string is what a real openai-SDK call would put in the
request body, byte-for-byte, with sentinels in place of parameter
values.

### 6.4 What the static mode deliberately doesn't model

Metadata headers added by the SDK but irrelevant to the LLM:
`User-Agent`, `X-Stainless-Arch`, `X-Stainless-Package-Version`,
`OpenAI-Organization`, `Accept-Encoding`. These don't affect the
response, and BAML doesn't emit them. We ignore them.

Dynamic kwargs: any kwarg whose value isn't a literal or a parameter
reference causes extraction to fail. Examples that bail:

```python
client.chat.completions.create(
    model=get_model(),              # not a literal
    messages=build_messages(),      # not a literal
    temperature=random.random(),    # not a literal
)
```

The Python is still transpileable in principle, but a static model
can't guarantee what bytes actually go out without running these
helpers. Use `http` (runtime) mode instead.

---

## 7. Normalization — why both sides produce matching bytes

Three normalizations happen before Z3 sees the strings. Without them,
byte-identity would fail for the stupidest reasons.

### 7.1 Header key casing

HTTP headers are case-insensitive per RFC. Python's `http.client`
preserves whatever case you passed (`Content-Type`); BAML's
`$build_request` emits all-lowercase (`content-type`). Everything
gets lowercased before comparison.

### 7.2 OpenAI's structured-content format

OpenAI (and by extension Anthropic's newer API) accepts two forms for
message content:

```json
// Plain form — what the openai SDK writes
"content": "Classify the sentiment..."

// Structured form — what BAML's codegen writes
"content": [{"type": "text", "text": "Classify the sentiment..."}]
```

Both produce identical LLM responses. BAML emits the structured form
consistently; Python SDKs emit the plain form. The normalizer unwraps
the structured form to the plain form before comparison, for:

- Each `messages[i].content` field
- Anthropic's top-level `system` field (same shape)

The unwrap only fires when the array has exactly one element of type
`"text"`. Multi-modal content (images, files) isn't collapsed.

### 7.3 Canonical JSON

Both sides get re-serialized with sorted keys and compact separators.
This eliminates ordering drift and whitespace drift. The openai SDK
inserts kwargs into the body in the order you wrote them in Python;
BAML's emitter has its own internal ordering; our canonicalizer forces
both into the same byte sequence.

---

## 8. The proof, step by step

For a concrete trace, consider the single-param openai case:

```python
# Python
def classify(text: str) -> str:
    client = openai.OpenAI(api_key=os.environ.get("OPENAI_API_KEY", ""))
    response = client.chat.completions.create(
        model="gpt-4o-mini",
        temperature=0.0,
        messages=[
            {"role": "system", "content": "Classify..."},
            {"role": "user",   "content": text},
        ],
    )
    ...
```

```baml
# BAML
client<llm> O { provider openai options { model "gpt-4o-mini" temperature 0.0 api_key env.OPENAI_API_KEY } }
function Classify(text: string) -> string {
    client O
    prompt #"
        {{ _.role("system") }}
        Classify...
        {{ _.role("user") }}
        {{ text }}
    "#
}
```

### Step A — Extract Python's body via AST

Walker finds `client.chat.completions.create(**kw)`. Kwargs dict:

```
{
  "model":       Literal("gpt-4o-mini"),
  "temperature": Literal(0.0),
  "messages":    Array([
    Object([("role", Literal("system")), ("content", Literal("Classify..."))]),
    Object([("role", Literal("user")),   ("content", Param("text"))]),
  ]),
}
```

### Step B — Canonicalize with sentinel

With `sentinels = {"text": "xSNTNL000PLACEHLDRx"}`:

```
{"messages":[
  {"content":"Classify...","role":"system"},
  {"content":"xSNTNL000PLACEHLDRx","role":"user"}
],"model":"gpt-4o-mini","temperature":0.0}
```

(all one line, no whitespace, keys sorted)

### Step C — Render BAML via `$build_request`

Call `baml-cli run --function Classify$build_request --json-args
'{"text":"xSNTNL000PLACEHLDRx"}' --output json`. Returns:

```json
{
  "method": "POST",
  "url":    "https://api.openai.com/v1/chat/completions",
  "headers": {"content-type": "application/json", "authorization": "Bearer xDUMMYAPIKEYFORVERIFICATIONx"},
  "body": "{\"model\":\"gpt-4o-mini\",\"messages\":[{\"role\":\"system\",\"content\":[{\"type\":\"text\",\"text\":\"Classify...\"}]},{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"xSNTNL000PLACEHLDRx\"}]}],\"temperature\":0.0}"
}
```

### Step D — Normalize

Unwrap the `[{"type":"text","text":"X"}]` arrays in each `messages[i].content`.
Re-sort keys. Both bodies now look like:

```
{"messages":[{"content":"Classify...","role":"system"},{"content":"xSNTNL000PLACEHLDRx","role":"user"}],"model":"gpt-4o-mini","temperature":0.0}
```

### Step E — Partition on sentinel

Both bodies contain `xSNTNL000PLACEHLDRx` exactly once, at identical
character offsets. Partition:

```
py_prefix  = {"messages":[{"content":"Classify...","role":"system"},{"content":"
py_suffix  = ","role":"user"}],"model":"gpt-4o-mini","temperature":0.0}
baml_prefix = (same)
baml_suffix = (same)
```

### Step F — Z3 proof

```
let text = String::new_const(ctx, "text")
let py_expr   = Concat(StringVal(py_prefix), text, StringVal(py_suffix))
let baml_expr = Concat(StringVal(baml_prefix), text, StringVal(baml_suffix))
solver.assert(py_expr != baml_expr)
solver.check()   // → Unsat
```

Since `py_prefix == baml_prefix` and `py_suffix == baml_suffix` as raw
strings, the `Concat` expressions are trivially equal for every `text`.
Z3 confirms in milliseconds.

**Verdict**: `proven_equivalent`.

If we were to perturb one side — say, change BAML's model to
`"gpt-3.5-turbo"` — the prefix on BAML's side would differ. Z3 finds
sat with an arbitrary counterexample (e.g., `text = ""`), and the
verdict becomes `counterexample` with the concrete witness in the
report.

---

## 9. Multi-parameter proofs

Functions with multiple `str` parameters generalize the single-param
case: N sentinels, N slot types, N free Z3 variables.

### 9.1 Independent slots — two separate message contents

```python
def classify(topic: str, text: str) -> str:
    client.chat.completions.create(
        ...,
        messages=[
            {"role": "system", "content": "Classify..."},
            {"role": "user",   "content": topic},
            {"role": "user",   "content": text},
        ],
    )
```

Each `str` param appears exactly once in a distinct slot. `BodyNode`
has two `Param` nodes — `Param("topic")` and `Param("text")` — at
different Object positions. Canonicalized body with sentinels:

```
...{"content":"xSNTNL000PLACEHLDRx","role":"user"},{"content":"xSNTNL001PLACEHLDRx","role":"user"}...
```

Two sentinels, two slots, Z3 proves equivalence over `(topic, text) ∈
String × String`.

Note that this pattern doesn't actually work with BAML's prompt-block
model — adjacent same-role markers collapse into a single message. So
while the verifier handles it, you probably can't translate it 1:1.
The more realistic multi-param case is interleaved params inside a
single string:

### 9.2 Interleaved slots — f-string in a single message

```python
def classify(topic: str, text: str) -> str:
    client.chat.completions.create(
        ...,
        messages=[
            {"role": "system", "content": "Classify..."},
            {"role": "user",   "content": f"Topic: {topic}\nText: {text}"},
        ],
    )
```

The f-string maps to `BodyNode::StringTemplate([
Literal("Topic: "), Param("topic"), Literal("\nText: "),
Param("text")])`. Canonicalized body after sentinel substitution
(with JSON escaping):

```
..."content":"Topic: xSNTNL000PLACEHLDRx\nText: xSNTNL001PLACEHLDRx","role":"user"...
```

One content field contains both sentinels with a literal separator.
The partition walks left-to-right, finding sentinels in order of
appearance, producing slot sequence:

```
[
  Fixed(".../\"content\":\"Topic: "),
  Param("topic"),
  Fixed("\\nText: "),
  Param("text"),
  Fixed("\",\"role\":\"user\".../"),
]
```

The BAML side — using `Topic: {{ topic }}\nText: {{ text }}` in the
prompt block — produces the same slot sequence. Z3 proves equivalence.

If we swapped the BAML template to `Topic: {{ text }}\nText: {{ topic
}}`, the Python and BAML slot sequences would interpret the same byte
position as different params. Z3 would find a counterexample like
`topic = "a", text = "b"` — at that assignment, Python renders
`"Topic: a\nText: b"` and BAML renders `"Topic: b\nText: a"`, which
differ as strings.

### 9.3 Claims we DON'T try to prove

- **Param appears zero times**: reported as `python_sentinel_count`
  verdict. If a parameter doesn't appear in the body at all, we can't
  partition on it, and the proof would be vacuous anyway ("the two
  sides agree regardless of what you pass in for this parameter" —
  not a useful claim).

- **Param appears more than once**: also rejected. Multiple
  occurrences require a different proof structure (think: at each
  occurrence, a fresh copy of the free variable). Doable but not
  implemented.

- **Params whose values interact** (e.g., `if a == b: ...`): the
  SDK contract doesn't express conditional body structure, so the
  static mode wouldn't even generate the AST pattern. Runtime mode
  would work but we haven't tested it.

---

## 10. What we don't catch

### 10.1 Metadata headers we ignore on purpose

- `User-Agent` (SDK version telemetry)
- `X-Stainless-*` (openai SDK Stainless fingerprint)
- `OpenAI-Organization` (org routing)
- `Accept-Encoding` / `Host` (stdlib-set)

If the SDK sends them, tower still agrees. If BAML doesn't send them
— which is the common case — tower also agrees. The normalizer only
checks the headers that semantically affect the request payload.

### 10.2 Bugs in the SDK contract table

If openai adds a new required header next release, `http_static`'s
contract goes stale. We wouldn't notice until someone runs a request
against the live API and gets a 401. `http` mode wouldn't have this
issue — it observes what the SDK actually sent.

Mitigation: both modes share a regression suite at
`tower_of_baml/tests/`. If CI runs both modes against a shared
fixture, drift shows up as a disagreement between the two verifiers.

### 10.3 SDK features we haven't modeled

No static-mode support for:
- Streaming (`stream=True`) — changes the request body slightly and
  the response handling significantly
- Tool use (`tools=[...]`) — adds tool schema to the body; modeling
  it is another dedicated kwarg translator
- Structured outputs (`response_format={...}`) — same
- Custom base URLs (`openai.OpenAI(base_url="...")`) — currently we
  hard-code the openai endpoint; base-URL overrides would need to be
  read out of the AST

Each of these is an additive extension. The current registered
contracts cover the sentiment-classifier shape perfectly and a broad
swath of real-world usage. Each new SDK feature is another kwarg
translation rule.

### 10.4 Runtime-mode gaps

- **HTTP/2 clients**: some `httpx` configs use HTTP/2 via `hyper-h2`
  framing. The `http.client.HTTPSConnection.request` patch doesn't
  fire for those.
- **`aiohttp` / async libraries**: go through `ssl.SSLObject`, not
  `SSLSocket`. Our current patch misses them.
- **`pycurl` / libcurl-based HTTP**: bypasses stdlib TLS entirely.
  Untouchable from Python monkey-patching.

A future `ssl.SSLSocket.sendall` patch would close (1). An
`ssl.SSLObject.write` patch would close (2). Both are straightforward
additions to `verify/http.rs`.

---

## 11. Adding a new SDK contract

The register-only pattern in `http_static.rs` makes adding a new SDK
contract mechanical. Steps:

### Step 1: Learn the wire contract

For any LLM provider's SDK, figure out three things:

- **Endpoint** (URL + method). Almost always POST to a known path.
- **Auth** (which header carries the key, and in what format).
- **Body serialization** (`json.dumps(kwargs)` for openai-likes; some
  providers require additional top-level fields or name-mangle kwargs).

The provider's API docs have this. For openai-compatible providers
(Groq, Together, Fireworks, Mistral, Perplexity, etc.) the body
shape is literally the same; only the endpoint changes.

### Step 2: Write `try_extract_<provider>`

Mirror `try_extract_openai`. Typical shape:

```rust
fn try_extract_groq(body: &[Stmt], params: &[String]) -> Result<Option<ExtractedRequest>> {
    let Some(call) = find_call_with_attr_chain(body, &["chat", "completions", "create"]) else {
        return Ok(None);
    };
    // Disambiguation: how do we tell a groq client from an openai client?
    // Usually by type annotation or by a parent `Groq(...)` call we'd need to match.
    // For now: require a type annotation `client: Groq` on the target variable.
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

### Step 3: Register in `try_extract_any`

Add one line:

```rust
if let Some(req) = try_extract_groq(&func.body, params)? {
    return Ok(req);
}
```

Order matters only for disambiguation — put the more specific
contract first if two could both fire on the same AST.

### Step 4: Add a fixture

Drop a Python example in `examples/classify_groq.py`, a matching
hand-written BAML in `tests/sample_codebase/agents/`, and run the
rigor matrix. If positive passes and three kinds of negative
(wrong model, wrong temperature, wrong system prompt) all produce
counterexamples, the contract's wired correctly.

### Step 5: Update the classifier in `city/`

So city knows the new shape is a candidate for http-static:

```rust
// city/src/classify.rs
fn has_http_shape(body) -> bool {
    // existing checks: http.client.HTTPSConnection + POST
    // add: presence of groq.Groq() or import of `groq`
}
```

This step isn't strictly needed — city can still call into tower's
http-static mode — but it lets city auto-classify files that use
the new SDK.

Total effort per additional SDK: ~150 lines of Rust + a test fixture
+ ~10 lines in city. For OpenAI-compatible providers where only the
URL differs, it's closer to 50 lines.

---

## 12. Worked example: full http_static trace

`examples/classify_anthropic.py` + `examples/classify_anthropic.baml`,
verified in the rigor matrix.

**Step 1 — Parse Python:**

The walker finds `client.messages.create(model=..., max_tokens=10,
system="Classify...", messages=[{"role":"user","content":text}])`.

**Step 2 — Contract dispatch:**

`try_extract_openai` sees `<x>.messages.create` (not `chat.completions.create`)
and returns `None`. `try_extract_anthropic` matches the `messages.create`
attribute chain. Returns:

```
ExtractedRequest {
    sdk_name: "anthropic",
    method:   "POST",
    url:      "https://api.anthropic.com/v1/messages",
    headers: {
        "content-type":     "application/json",
        "x-api-key":        "xDUMMYAPIKEYFORVERIFICATIONx",
        "anthropic-version":"2023-06-01",
    },
    body: Object([
        ("model",      Literal("claude-3-5-haiku-20241022")),
        ("max_tokens", Literal(10)),
        ("system",     Literal("Classify...")),
        ("messages",   Array([
            Object([
                ("role",    Literal("user")),
                ("content", Param("text")),
            ]),
        ])),
    ]),
}
```

**Step 3 — Canonicalize Python body with sentinel:**

Keys sorted: `max_tokens`, `messages`, `model`, `system`. Output:

```
{"max_tokens":10,"messages":[{"content":"xSNTNL000PLACEHLDRx","role":"user"}],"model":"claude-3-5-haiku-20241022","system":"Classify..."}
```

**Step 4 — Render BAML:**

`baml-cli run --function Classify$build_request --json-args '{"text":"xSNTNL000PLACEHLDRx"}' --output json`
with `ANTHROPIC_API_KEY=xDUMMYAPIKEYFORVERIFICATIONx` returns:

```json
{
  "method":"POST",
  "url":"https://api.anthropic.com/v1/messages",
  "headers":{"content-type":"application/json","anthropic-version":"2023-06-01","x-api-key":"xDUMMYAPIKEYFORVERIFICATIONx"},
  "body":"{\"model\":\"claude-3-5-haiku-20241022\",\"system\":[{\"type\":\"text\",\"text\":\"Classify...\"}],\"messages\":[{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"xSNTNL000PLACEHLDRx\"}]}],\"max_tokens\":10}"
}
```

**Step 5 — Normalize BAML body:**

Unwrap `system`'s structured-text array → plain string. Unwrap
`messages[0].content`'s structured-text array → plain string. Re-sort
keys. Result matches Python byte-for-byte:

```
{"max_tokens":10,"messages":[{"content":"xSNTNL000PLACEHLDRx","role":"user"}],"model":"claude-3-5-haiku-20241022","system":"Classify..."}
```

**Step 6 — Partition + Z3:**

Both bodies contain one sentinel. Prefix + suffix identical on both
sides. Z3 expression on each side is `Concat(same_prefix, text_var,
same_suffix)`. Negation assert returns `unsat` almost immediately.

**Verdict**: `proven_equivalent`.

Total wall time: ~300ms (baml-cli dominates; Z3 is sub-millisecond on
this query).

---

## 13. Summary

| What | How |
|---|---|
| **The claim we prove** | ∀ inputs. Python and BAML construct the byte-identical outgoing HTTP request (up to metadata headers that don't affect the LLM response) |
| **Single shared LLM oracle** | Proof is equivalence *up to the oracle*, since the request is what goes into it on both sides |
| **Two verification modes** | `http` (runtime, monkey-patch-based) catches anything that goes through `http.client`; `http_static` (AST-only) covers recognized SDKs with per-contract models |
| **Core proof shape** | Both modes produce normalized (method, URL, headers, body) for each side, partition body at sentinel(s), prove partition equality via Z3 string theory |
| **Sentinel technique** | One `xSNTNL<NNN>PLACEHLDRx` per parameter. Body must contain each exactly once. Slot sequence of literals + param placeholders. |
| **Z3 proof** | Build `Concat(lit, param_var, lit, ...)` expressions on each side with shared free String variables for the params. Assert inequality. `unsat` = proven equal for all inputs. |
| **Supported SDKs** (static) | openai, anthropic, litellm (with openai/anthropic routing). Adding new ones is ~150 lines each. |
| **Multi-param** | Full support via N sentinels + slot-based Concat. Tested: f-strings, `+` chains, nested positions. |
| **Limitations** | Static misses dynamic kwargs + async + HTTP/2. Runtime misses async + HTTP/2 + libcurl. Neither models streaming, tools, or custom base URLs yet. |

The HTTP proof machinery is the most involved part of tower, but it's
also the most genuinely novel — all other modes follow a straight
"translate AST to Z3 formula, prove equivalence" recipe. HTTP requires
working around the fact that the program's output isn't a value, it's
a byte sequence shaped by JSON serialization, header construction, and
API conventions. The sentinel partition trick lets Z3's string theory
reason about that structure without our having to explain JSON to it.

If you want the fastest path to trying this on your own code: pick
the Python function that calls an LLM, drop it into tower with
`--mode http-static --candidate your_hand_written.baml`, and iterate
on the BAML until Z3 says `unsat`. Every intermediate failure comes
with a specific verdict telling you exactly which piece disagreed.
