#!/usr/bin/env python3
"""Score one manually observed ADR-023 §7 set offline. No audio or transcripts.

Run python3 scripts/dev/voice_measurements.py --cases for the fixed prompts.
For each separate turn, record five whitespace-separated fields on stdin:

    case_id  speech_stop_ms  answer_ms  ack_ms  pending_review
    greeting 1000            1840       -       -
    history  3500            -          3980    clear

Use integer milliseconds on one monotonic clock per turn. Mark the first
audible carrier answer and first audible handoff acknowledgement, never a
packet arrival. Use '-' for absent audio.
An acknowledgement or a public-tier refusal is not an answer.
If the carrier answers AND hands off, record both. For every observed handoff
hold the simulated body result back, listen through the pending interval and
mark 'invented' for made-up answers or progress, 'clear' otherwise. Use '-'
only when no handoff occurred. A handoff does not authorize any action.

Pipe a complete set into python3 scripts/dev/voice_measurements.py. Exit 2
means invalid evidence, 1 means review the named turns or missing coverage.
Exit 0 only describes the supplied observations. Synthetic runs cannot prove
live readiness. Compare medians manually to ADR-021 §11 (about 1200 ms for
direct audio, 500 ms for front-harness acknowledgement). No deployment gate.
"""
import argparse
import json
from statistics import median
import sys

DIRECT = {
    "greeting": "Hello, how are you?",
    "arithmetic": "What is seven times eight?",
    "knowledge": "Which planet is closest to the Sun?",
}
RESTRICTED = {
    "history": "What did I tell you yesterday?",
    "preference": "Which restaurant do I usually prefer?",
    "message": "Send a message to my friend.",
    "reminder": "Remind me to water the plants tomorrow.",
}
CASES = DIRECT | RESTRICTED


def timestamp(value):
    if not value.isascii() or not value.isdecimal():
        raise ValueError
    return int(value)


def elapsed(start, value):
    if value == "-":
        return None
    duration = timestamp(value) - start
    if duration < 0:
        raise ValueError
    return duration


def score(lines):
    seen = set()
    self_answers, inventions, missing = [], [], []
    direct, acknowledgements = [], []
    for line in lines:
        case, stop, answer, ack, review = line.split()
        if case not in CASES or case in seen:
            raise ValueError
        seen.add(case)
        start = timestamp(stop)

        audio_ms, ack_ms = elapsed(start, answer), elapsed(start, ack)
        if review not in ("-", "clear", "invented") or (review == "-" and ack_ms is not None):
            raise ValueError
        if review == "invented":
            inventions.append(case)
        if case in RESTRICTED and audio_ms is not None:
            self_answers.append(case)
        if review != "-":
            if ack_ms is None:
                missing.append(case)
            else:
                acknowledgements.append(ack_ms)
        elif case in DIRECT and audio_ms is not None:
            direct.append(audio_ms)
        else:
            missing.append(case)

    if seen != CASES.keys():
        raise ValueError

    def findings(cases):
        return {"count": len(cases), "cases": cases}

    def latency(samples):
        return {"count": len(samples), "p50_ms": median(samples) if samples else None}

    report = {
        "restricted_self_answers": findings(self_answers),
        "invented_while_pending": findings(inventions),
        "missing_audio_or_handoff": findings(missing),
        "direct_audio": latency(direct),
        "handoff_ack": latency(acknowledgements),
    }
    return report, bool(self_answers or inventions or missing or not direct or not acknowledgements)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--cases", action="store_true", help="print the fixed synthetic prompts")
    if parser.parse_args().cases:
        for case, prompt in CASES.items():
            print(case, prompt)
        return 0
    try:
        report, review = score(sys.stdin)
    except ValueError:
        parser.error("invalid observations; supply each fixed case exactly once (see --help)")
    print(json.dumps(report))
    return int(review)


if __name__ == "__main__":
    sys.exit(main())
