"""http_static example: sentiment classifier via LiteLLM (openai backend)."""

import os
import litellm


def classify(text: str) -> str:
    response = litellm.completion(
        model="openai/gpt-4o-mini",
        temperature=0.0,
        messages=[
            {"role": "system",
             "content": "Classify the sentiment of the text. "
                        "Reply with exactly one word: "
                        "positive, negative, or neutral."},
            {"role": "user", "content": text},
        ],
    )
    return response.choices[0].message.content.strip().lower()


if __name__ == "__main__":
    import sys
    print(classify(sys.argv[1]))
