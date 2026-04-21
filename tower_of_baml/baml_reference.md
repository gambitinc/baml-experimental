# BAML language reference (for the transpiler's LLM)

This is a short, curated summary of the BAML language subset the transpiler
targets. It is inserted verbatim into every LLM prompt (see `transpile.py`),
playing the role of the "formal semantics of target DSL operators"
described in §2.2.2 Phase 1 of the LLMLift paper.

Keep it tight. More information is not better — the LLM must reliably
produce code in the handful of patterns below.

---

## About the language

BAML is a **turing-complete typed language** that compiles to bytecode for
the Bex virtual machine. It is NOT the old BAML DSL that only described
LLM functions. Files end in `.baml` and are executed with:

```
baml-cli run --from <dir> --function Name --json-args '{"x": 1, "y": 2}'
```

A `.baml` file contains top-level declarations (functions, classes, enums,
type aliases). For the experiment we only generate **functions**.

---

## Primitive types

| Type        | Literal examples              |
|-------------|-------------------------------|
| `int`       | `0`, `42`, `-7`               |
| `float`     | `0.0`, `3.14`                 |
| `bool`      | `true`, `false`               |
| `string`    | `"hello"`, `"multi\nline"`    |
| `T[]`       | `[1, 2, 3]`, `[]`             |
| `map<K, V>` | `{"a": 1, "b": 2}`            |
| `T?`        | optional (may be `null`)      |

---

## Function syntax

```
function Name(param1: type1, param2: type2) -> ReturnType {
    // statements...
    return <expr>;
}
```

Parameters have required `: type` annotations. Return types are required.
The final statement must be a `return` (unless the body is a single
tail expression — see below).

### Examples

```baml
// Pure arithmetic
function Add(x: int, y: int) -> int {
    return x + y;
}

// Local variables
function Double(x: int) -> int {
    let y = x * 2;
    return y;
}

// String concatenation and interpolation
function Greet(name: string) -> string {
    return "Hello, " + name + "!";
}
```

---

## Statements

| Form                               | Meaning                                       |
|------------------------------------|-----------------------------------------------|
| `let x = <expr>;`                  | declare + initialize (type inferred)          |
| `let x: T = <expr>;`               | declare with explicit type                    |
| `x = <expr>;`                      | reassign (variable must already exist)        |
| `x += <expr>;` / `-=` / `*=`       | compound assignment                           |
| `return <expr>;`                   | return from function                          |
| `while <cond> { ... }`             | while loop                                    |
| `for i in <iterable> { ... }`      | for loop (iterates over arrays)               |
| `if <cond> { ... } else { ... }`   | conditional; `else` optional                  |

Statements end with `;` (including `let`, `return`, assignments).
Blocks use `{ ... }`. No indentation rules.

### Example — a `while` loop

```baml
function SumTo(n: int) -> int {
    let s = 0;
    let i = 1;
    while i <= n {
        s = s + i;
        i = i + 1;
    }
    return s;
}
```

---

## Expressions

**Arithmetic**: `+`, `-`, `*`, `/` (integer division when both operands are `int`)
**Comparison**: `<`, `<=`, `>`, `>=`, `==`, `!=`
**Logical**: `&&`, `||`, `!`
**String**: `+` (concatenation)
**Unary**: `-x`, `!x`
**Call**: `F(arg1, arg2)`
**Index**: `arr[i]`, `m["key"]`
**Field access**: `obj.field`

### Array and map literals

```baml
let xs: int[] = [1, 2, 3];
let m = {"count": 3, "max": 10};
```

### Record (class instance) literals

If you need to return a struct-like value, define a class at the top level
and construct instances with `ClassName { field: val, ... }`:

```baml
class Point {
    x int
    y int
}

function MakePoint(a: int, b: int) -> Point {
    return Point { x: a, y: b };
}
```

---

## Classes and enums (for typed returns)

```baml
class Request {
    method   string
    url      string
    headers  map<string, string>
    body     string
}

enum Status {
    Ok
    Error
}
```

Class fields are declared on their own line (no commas). Enum variants are
PascalCase. Neither needs trailing commas.

---

## What the LLM should NOT do

- Do **not** add `client<llm> { ... }` blocks unless the program actually
  calls an LLM (the experiment's programs do not).
- Do **not** use Python-style syntax: no `def`, no `self`, no `:` at the
  end of `if` / `while`, no indentation-based blocks.
- Do **not** omit semicolons or explicit `return`.
- Do **not** add comments explaining your translation — just emit code.
- Do **not** include a `generators.baml` file — we run BAML directly on
  the Bex engine, not via generated client stubs.

---

## Output format

Wrap the entire BAML source in exactly one fenced block:

\`\`\`baml
<code here>
\`\`\`

No preamble, no explanation. The transpiler extracts the block and
discards everything else.
