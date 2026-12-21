import re, collections, subprocess

DECL_RE = re.compile(r'^((?:(?:///|#\[).*\n)*)pub (?:struct|enum) (\w+)[^\n{;]*\{\n(.*?)^\}', re.S | re.M)
PATH = 'crates/lingua/src/providers/openai/generated.rs'


def parse(src):
    structs = {}
    for m in DECL_RE.finditer(src):
        header, name, body = m.group(1), m.group(2), m.group(3)
        recs, cur = [], []
        for line in body.splitlines():
            s = line.strip()
            cur.append(s)
            if s.endswith(',') and not s.startswith('#[') and not s.startswith('///'):
                recs.append('\n'.join(cur))
                cur = []
        if cur:
            recs.append('\n'.join(cur))
        structs.setdefault(name, []).append((header, recs))
    return structs


old = parse(subprocess.run(['git', 'show', 'HEAD:' + PATH], capture_output=True, text=True, check=True).stdout)
new = parse(open(PATH).read())
print("decl count old/new:", len(old), len(new))
print("names added:", sorted(set(new) - set(old)))
print("names removed:", sorted(set(old) - set(new)))

problems = []
reordered = []
for name in sorted(set(old) & set(new)):
    o, n = old[name], new[name]
    if len(o) != len(n):
        problems.append((name, "duplicate-decl-count"))
        continue
    for (oh, orecs), (nh, nrecs) in zip(o, n):
        if oh != nh:
            problems.append((name, "header/derive/serde-attr changed"))
        if collections.Counter(orecs) != collections.Counter(nrecs):
            problems.append((name, "FIELD CONTENT CHANGED"))
            print("---", name)
            for r in set(orecs) - set(nrecs):
                print("  ONLY OLD:", r.replace('\n', ' | '))
            for r in set(nrecs) - set(orecs):
                print("  ONLY NEW:", r.replace('\n', ' | '))
        elif orecs != nrecs:
            reordered.append(name)

print()
print("reordered-only decls (%d): %s" % (len(reordered), reordered))
print("PROBLEMS:", problems if problems else "none")
