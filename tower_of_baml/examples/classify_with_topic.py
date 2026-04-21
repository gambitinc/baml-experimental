"""http_static example: TWO string parameters interleaved with literals
inside a single user-message body. Both params must reach the wire in
the right slots, with the same fixed-text separator between them on
both sides."""

import os
from openai import OpenAI

client = OpenAI(api_key=os.environ.get("OPENAI_API_KEY", ""))


def classify_topic_text(topic: str, text: str) -> str:
    response = client.chat.completions.create(
        model="gpt-4o-mini",
        temperature=0.0,
        messages=[
            {"role": "system",
             "content": "Classify the sentiment of the text. "
                        "Reply with exactly one word: "
                        "positive, negative, or neutral."},
            {"role": "user",
             "content": f"Topic: {topic}\nText: {text}"},
        ],
    )
    return response.choices[0].message.content.strip().lower()


if __name__ == "__main__":
    import sys
    print(classify_topic_text(sys.argv[1], sys.argv[2]))
