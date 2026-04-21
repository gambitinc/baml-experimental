"""HTTP: sentiment classifier via OpenAI chat completions."""

import http.client
import json
import os

API_KEY = os.environ.get("OPENAI_API_KEY", "")


def classify_sentiment(text: str) -> str:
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
    print(classify_sentiment(sys.argv[1]))
