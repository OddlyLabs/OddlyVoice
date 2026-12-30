"""Compare character-level ROVER against single engines on exported public-corpus transcripts."""

import argparse
from collections import defaultdict
import importlib.util
from itertools import permutations
import json
from pathlib import Path
import unicodedata


ENGINES = ("SAPI zh-CN", "Vosk", "whisper.cpp")


def edits(reference, hypothesis):
    row = list(range(len(hypothesis) + 1))
    for index, char in enumerate(reference, 1):
        previous, row[0] = row[0], index
        for offset, other in enumerate(hypothesis, 1):
            row[offset], previous = min(
                row[offset] + 1, row[offset - 1] + 1, previous + (char != other)
            ), row[offset]
    return row[-1]


def audit(samples, rover, normalize):
    scores = defaultdict(lambda: [0, 0, 0, 0])

    def record(name, output, reference):
        if output is None:
            return
        errors = edits(reference, output)
        score = scores[name]
        score[0] += 1
        score[1] += errors == 0
        score[2] += errors
        score[3] += len(reference)

    for sample in samples:
        raw = sample["candidates"]
        reference = normalize(sample["reference"])
        assert reference
        candidates = {name: normalize(text) for name, text in raw.items()}
        for name in ENGINES:
            record(name, candidates.get(name, ""), reference)
        present = tuple(text for text in candidates.values() if text)
        if present:
            record("Best available candidate", min(present, key=lambda h: edits(reference, h)), reference)

        # This baseline does not implement the production commit safeguards.
        winner = next((text for text in present if present.count(text) > len(ENGINES) // 2), None)
        record("Character-normalized whole-transcript majority", winner, reference)

        for order in permutations(ENGINES):
            inputs = [candidates[name] for name in order if candidates.get(name)]
            output = rover.fit(inputs) if inputs else ""
            record("ROVER / " + " > ".join(order), output, reference)

    for name, (outputs, exact, errors, chars) in scores.items():
        print(f"{name}: {outputs}/{len(samples)} outputs, {exact} exact, {errors}/{chars} edits, CER={errors/chars:.2%}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("transcripts", nargs="+", type=Path)
    parser.add_argument("--rover", required=True, type=Path, help="OpenVoiceOS rover.py")
    args = parser.parse_args()

    from opencc import OpenCC

    spec = importlib.util.spec_from_file_location("upstream_rover", args.rover)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    rover = module.ROVER(tokenizer=list, detokenizer="".join)
    to_simplified = OpenCC("t2s").convert

    for path in args.transcripts:
        samples = json.loads(path.read_text(encoding="utf-8"))
        for convert in (False, True):
            def normalize(text):
                if convert:
                    text = to_simplified(unicodedata.normalize("NFKC", text).casefold())
                return "".join(char for char in text if char.isalnum())

            print(f"\n{path.name} | simplified/NFKC/casefold={convert}")
            audit(samples, rover, normalize)


if __name__ == "__main__":
    main()
