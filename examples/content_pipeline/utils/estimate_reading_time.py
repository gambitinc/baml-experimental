"""Utility: estimate reading time in seconds from paragraphs + words-per-paragraph."""


def estimate_reading_time(paragraphs: int, words_per_paragraph: int) -> int:
    return paragraphs * words_per_paragraph - paragraphs + 5


if __name__ == "__main__":
    import sys
    print(estimate_reading_time(int(sys.argv[1]), int(sys.argv[2])))
