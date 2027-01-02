"""counts.py <raw log> [<saved .findings to compare with>]: what the first-hour job has found."""
import json
import re
import sys

STAMP = re.compile(r"^\ufeff?\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+Z ")
COLOR = re.compile(r"\x1b\[[0-9;]*m")
part, parts, order = "before the trials", {}, []
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    line = COLOR.sub("", STAMP.sub("", line.rstrip("\n")))
    head = re.match(r"=== FIRST HOUR, (\w+)", line)
    if head:
        part = f"hour {head[1]}"
    elif "PANICS AND CRASH REPORTS" in line:
        part = "panics and crashes"
    elif re.match(r"=== tools/(mac|win)-give/run.mjs", line):
        part = "between"
    if line.startswith('{"found"') or line.startswith('{"what"'):
        try:
            value = json.loads(line)
        except ValueError:
            continue
        if part == "before the trials":
            part = "saved"
        facts = value["found"]
        right = facts.get("right") if isinstance(facts, dict) else None
        parts.setdefault(part, []).append((value["what"], right, facts))
for name, all in parts.items():
    ok = sum(1 for _, right, _ in all if right is True)
    wrong = [(what, facts) for what, right, facts in all if right is False]
    print(f"\n## {name}: {ok} OK, {len(wrong)} WRONG, {len(all) - ok - len(wrong)} without a verdict")
    for what, facts in wrong:
        facts = {k: v for k, v in facts.items() if k not in ("right", "seen", "host", "session", "all", "pictures")}
        print("   WRONG", what, json.dumps(facts, ensure_ascii=False)[:600])
if len(sys.argv) > 2:
    old = {}
    for line in open(sys.argv[2], encoding="utf-8", errors="replace"):
        m = re.match(r"\d+: (OK   |WRONG )(.*?) => ", line)
        if m:
            old.setdefault(m[2], []).append(m[1].strip())
    new = {}
    for what, right, _ in parts.get("saved", []):
        if right is not None:
            new.setdefault(what, []).append("OK" if right else "WRONG")
    print("\n## saved trial against the results of before (only what differs)")
    for what in sorted(set(old) | set(new)):
        if old.get(what) != new.get(what):
            print(f"   {what}: before {old.get(what)}, now {new.get(what)}")
print("\n## first hour, step by step")
steps = {}
for version in ("new", "before"):
    for what, right, facts in parts.get(f"hour {version}", []):
        if what.startswith("hour: ") and isinstance(facts, dict):
            steps.setdefault(what[6:], {}).setdefault(version, []).append("ok" if right else "WRONG")
for what, by in steps.items():
    print(f"   {what}: " + "; ".join(f"{version} {' '.join(all)}" for version, all in by.items()))
