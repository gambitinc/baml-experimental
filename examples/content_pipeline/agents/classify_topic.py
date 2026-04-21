"""Agent: classify the article topic via the openai SDK."""

import os
from openai import OpenAI

client = OpenAI(api_key=os.environ.get("OPENAI_API_KEY", ""))


def classify_topic(text: str) -> str:
    response = client.chat.completions.create(
        model="gpt-4o-mini",
        temperature=0.0,
        messages=[
            {"role": "system",
             "content": "Classify the article's topic. "
                        "Reply with exactly one word from: "
                        "politics, technology, sports, health, other."},
            {"role": "user", "content": text},
        ],
    )
    return response.choices[0].message.content.strip().lower()


if __name__ == "__main__":
    import sys
    print(classify_topic(sys.argv[1]))
