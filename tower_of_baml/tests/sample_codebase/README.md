# sample_codebase — test fixtures for city + tower

A small mixed Python corpus we use to exercise `city` end-to-end. The
expected outcomes:

| File | Expected classification | Reason |
|---|---|---|
| `math/add.py` | `arithmetic` | single return, integer binop |
| `math/double.py` | `arithmetic` | single return, int multiplication |
| `math/linear.py` | `arithmetic` | `m*x + b` |
| `strings/greet.py` | `string` | return concatenates `str` params |
| `strings/build_url.py` | `string` | five-piece URL concatenation |
| `loops/sum_to.py` | `loop` | while-loop body + `@tower-pre` / `@tower-spec` docstring annotations |
| `loops/sum_to_unspec.py` | `skip` | loop shape but no annotations → can't build Hoare triples |
| `agents/classify_sentiment.py` | `http` | POSTs to OpenAI via `http.client` — request-equivalence verified via Z3 string theory |
| `skip_these/with_io.py` | `skip` | uses HTTP but `HEAD`, not POST — http mode only covers OpenAI-style chat completions |
| `skip_these/with_class.py` | `skip` | no top-level function |
| `skip_these/empty.py` | `skip` | no function at all |

Run city on this directory:

```bash
city tower_of_baml/tests/sample_codebase /tmp/sample_baml
```

city mirrors the directory structure into `/tmp/sample_baml`,
transpiles each transpilable file via tower, and writes a
`.city_report.json` at the destination summarizing what happened.
