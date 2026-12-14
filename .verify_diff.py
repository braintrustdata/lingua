import subprocess, collections, re, sys

diff = subprocess.run(
    ["git", "diff", "-U0", "--", "crates/lingua/src/providers/openai/generated.rs"],
    capture_output=True, text=True, check=True).stdout

removed, added, other = collections.Counter(), collections.Counter(), collections.Counter()
for line in diff.splitlines():
    if line.startswith(("+++", "---", "@@", "diff ", "index ")):
        continue
    if line.startswith("-"):
        bucket, body = removed, line[1:]
    elif line.startswith("+"):
        bucket, body = added, line[1:]
    else:
        continue
    s = body.strip()
    if s.startswith("pub "):
        bucket[s] += 1
    else:
        other[("-" if bucket is removed else "+", s)] += 1

print("removed field-line multiset size:", sum(removed.values()))
print("added   field-line multiset size:", sum(added.values()))
print("MULTISETS IDENTICAL:", removed == added)
if removed != added:
    print("only-removed:", (removed - added).most_common())
    print("only-added:  ", (added - removed).most_common())

print("\nnon-'pub' changed lines (count=%d distinct):" % len(other))
for (sign, s), n in other.most_common(50):
    print(f"  {sign} x{n}: {s[:120]!r}")
