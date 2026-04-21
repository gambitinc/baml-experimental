"""Ingest: ask an LLM to extract a headline via raw http.client POST."""

import http.client
import json
import os

API_KEY = os.environ.get("OPENAI_API_KEY", "")


def fetch_headline(text: str) -> str:
    conn = http.client.HTTPSConnection("api.openai.com")
    conn.request(
        "POST", "/v1/chat/completions",
        json.dumps({
            "model": "gpt-4o-mini",
            "temperature": 0.0,
            "messages": [
                {"role": "system",
                 "content": "Return a short headline summarizing the article. "
                            "Reply with one sentence only."},
                {"role": "user", "content": text},
            ],
        }),
        {"Content-Type": "application/json",
         "Authorization": f"Bearer {API_KEY}"},
    )
    data = json.loads(conn.getresponse().read())
    conn.close()
    return data["choices"][0]["message"]["content"].strip()


if __name__ == "__main__":
    import sys
    print(fetch_headline(sys.argv[1]))
