"""Library example: sum signed integer lines from shell output_ids."""

import json
import re
import sys


def aggregate(inputs):
    results = {}
    for key, text in inputs.items():
        count = total = invalid = 0
        for line in re.split(r"\r\n?|\n", text):
            if re.fullmatch(r"[+-]?[0-9]{1,40}", line):
                count += 1
                total += int(line)
            elif line:
                invalid += 1
        results[key] = {"count": count, "sum": str(total), "invalid": invalid}
    return results


if __name__ == "__main__":
    print(json.dumps(aggregate(json.load(sys.stdin.buffer)), separators=(",", ":")))
