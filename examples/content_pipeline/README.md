# content_pipeline — sample AI workflow for city

A small but realistic research-assistant pipeline. An article URL goes
in; a structured summary comes out. Along the way, several LLM calls
happen via different SDKs, plus a handful of pure utility functions.

We use this as the end-to-end demo for `city` — a codebase with every
transpilation mode represented, plus the kinds of files that should be
skipped. If you run `city` on this folder, you get a full tour of the
verifier's behavior in one ~12-file pass.

## Structure

```
content_pipeline/
├── ingest/
│   └── fetch_headline.py          # raw http.client POST to OpenAI  → http
├── agents/
│   ├── classify_topic.py          # openai SDK, 1 param             → http-static (openai)
│   ├── extract_entities.py        # anthropic SDK                   → http-static (anthropic)
│   ├── summarize.py               # litellm (openai backend)        → http-static (litellm)
│   └── compose_brief.py           # openai SDK, 2 params (f-string) → http-static multi-param
├── utils/
│   ├── estimate_reading_time.py   # int arithmetic                  → arithmetic
│   ├── build_share_url.py         # string concatenation            → string
│   └── tally_matches.py           # while loop + @tower annotations → loop
├── nontranspilable/
│   ├── pipeline_orchestrator.py   # a class — orchestrates everything
│   └── http_probe.py              # http.client HEAD (not POST)
├── config/
│   └── settings.py                # module-level constants only
└── main.py                        # top-level CLI runner
```

Run:

```bash
city examples/content_pipeline /tmp/pipeline_baml -v
```

Expected outcome: 7 verified transpilations, 4 skipped (one per skip
reason), 0 failures. See the top-level `README.md` for the full
play-by-play.
