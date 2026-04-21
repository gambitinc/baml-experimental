"""HTTP-mode example: sentiment classifier that POSTs to OpenAI.

Uses only stdlib (`http.client` + `json` + `os`) so the transpiler sees
a pure request-building pattern. The verifier will render this function
with a sentinel input, render the equivalent BAML request, and prove
byte-identity over all possible inputs.
"""

import http.client
import json
import os

API_KEY = os.environ.get("OPENAI_API_KEY", "")


def classify(text: str) -> str:
    conn = http.client.HTTPSConnection("api.openai.com")
    conn.request(
        "POST", "/v1/chat/completions",
        json.dumps({
            "model": "gpt-4o-mini",
            "temperature": 0.0,
            "messages": [
                {"role": "system",
                 "content": "Classify the sentiment of the text. "
                            "Reply with exactly one word: "
                            "positive, negative, or neutral."},
                {"role": "user", "content": text},
            ],
        }),
        {"Content-Type": "application/json",
         "Authorization": f"Bearer {API_KEY}"},
    )
    data = json.loads(conn.getresponse().read())
    conn.close()
    return data["choices"][0]["message"]["content"].strip().lower()


if __name__ == "__main__":
    import sys
    print(classify(sys.argv[1]))
