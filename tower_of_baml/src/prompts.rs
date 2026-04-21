//! Prompt construction — language reference + mode-specific task
//! instructions. The reference is compiled in at build time.

pub const BAML_REFERENCE: &str = include_str!("../baml_reference.md");

pub const ARITHMETIC_TASK: &str = r#"# Task: arithmetic transpilation

Transpile the Python function `{PY_FUNC}({PY_PARAMS})` to a BAML function
named `{BAML_FUNC}` with the same parameter names and integer types.

Constraints:
- Body is a single `return <expr>;`
- `<expr>` uses only: integer literals, parameters, and +, -, *, parentheses
- No `client<llm>` block — this is pure arithmetic

Python source:
```python
{SOURCE}
```
"#;

pub const LOOP_TASK: &str = r#"# Task: loop transpilation with invariant

Transpile the Python function `{PY_FUNC}({PY_PARAMS})` to a BAML function
named `{BAML_FUNC}`. The Python uses a `while` loop; your BAML must use
the same structure and you must supply a loop invariant as a comment.

Constraints:
- Use `let <name> = <expr>;` for initializers before the loop, with the
  SAME names as the Python local variables
- Use `while <cond> { ... }` — body is one or more assignments
- After the loop, `return <expr>;`
- **IMPORTANT**: directly above the `while`, include a comment:
      // @invariant: <boolean expression>
  Variables in the invariant are: the parameters ({PY_PARAMS}) plus any
  let-bound locals. Operators allowed: +, -, *, /, ==, !=, <, <=, >, >=,
  &&, ||, !, parentheses.

Python source:
```python
{SOURCE}
```
"#;

pub const STRING_TASK: &str = r#"# Task: string-concatenation transpilation

Transpile the Python function `{PY_FUNC}({PY_PARAMS})` to a BAML function
named `{BAML_FUNC}` with the same parameter names and string types.

Constraints:
- Body is a single `return <expr>;`
- `<expr>` uses only: string literals (double-quoted), parameters, `+` for
  concatenation, and parentheses
- No formatting functions, no method calls
- Include exactly the same string pieces the Python uses, in the same
  semantic order

Python source:
```python
{SOURCE}
```
"#;

pub const HTTP_TASK: &str = r##"# Task: HTTP / agentic transpilation

The Python function `{PY_FUNC}({PY_PARAMS})` makes an LLM API call by POST-ing a
JSON body to `/v1/chat/completions` (OpenAI format) via `http.client`. Your BAML
must construct the **byte-identical** outgoing HTTP request for every possible
input string.

Output a BAML file with:

1. A `client<llm>` block at the top level. Match the Python's model exactly
   (e.g. `"gpt-4o-mini"`), use `temperature 0.0` (or whatever the Python sets),
   and `api_key env.OPENAI_API_KEY`.

2. A `function {BAML_FUNC}({PY_PARAMS}: string) -> string` block.

3. Inside the function, a `prompt #" ... "#` block that uses role markers so
   the rendered request has the same message structure as the Python's
   `messages` array. Use:

       {{{{ _.role("system") }}}}
       <system message text, VERBATIM from the Python>
       {{{{ _.role("user") }}}}
       {{{{ {PY_PARAMS} }}}}

4. Return type `string` (NOT an enum). An enum return causes BAML to emit
   `response_format` fields that the Python doesn't have, which breaks
   byte-identity.

The verifier will call `{BAML_FUNC}$build_request` with a sentinel input,
render the equivalent Python request, and prove the two are equal over all
possible inputs. Make the system prompt text match the Python's system
content exactly (including punctuation and whitespace).

Python source:
```python
{SOURCE}
```
"##;

pub const HTTP_STATIC_TASK: &str = r##"# Task: HTTP transpilation (openai SDK, statically verified)

The Python function `{PY_FUNC}({PY_PARAMS})` calls OpenAI via the `openai`
Python SDK (`openai.OpenAI(...).chat.completions.create(...)`). Your BAML
must construct a chat-completions request whose method, URL, required
headers, and canonical JSON body are byte-identical to what the SDK emits.

The verifier is PURE STATIC: it never executes the Python, it reads
the SDK call's kwargs directly from the AST. That means your BAML's
`prompt` block must produce exactly the same `messages` array the
Python's `messages=[...]` kwarg specifies.

Output a BAML file with:

1. A `client<llm>` block. Provider `openai`, `model` matching the Python's
   `model=...` kwarg exactly, `temperature` matching if set, and
   `api_key env.OPENAI_API_KEY`.

2. A `function {BAML_FUNC}({PY_PARAMS}: string) -> string` block.

3. Inside the function, a `prompt #" ... "#` block that uses role markers
   to reproduce the Python's messages list:

       {{{{ _.role("system") }}}}
       <system message text, VERBATIM from the Python>
       {{{{ _.role("user") }}}}
       {{{{ {PY_PARAMS} }}}}

4. Return type `string`. An enum return would cause BAML to emit
   `response_format` fields that the openai SDK call doesn't have.

Match every piece of the system prompt's text exactly (whitespace,
punctuation, everything). The verifier compares canonical JSON
byte-for-byte.

Python source:
```python
{SOURCE}
```
"##;

pub fn build(task: &str, py_func: &str, py_params: &[String], baml_func: &str, source: &str) -> String {
    let task_filled = task
        .replace("{PY_FUNC}", py_func)
        .replace("{PY_PARAMS}", &py_params.join(", "))
        .replace("{BAML_FUNC}", baml_func)
        .replace("{SOURCE}", source);
    format!("{}\n\n---\n\n{}", BAML_REFERENCE, task_filled)
}
