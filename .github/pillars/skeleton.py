#!/usr/bin/env python3
"""Pillar skeleton: the load-bearing surface of a repo, as sorted plain-text lines.

A change is a pillar change when it changes the skeleton (public interfaces of shared
modules, module graph, dependencies, entry points, schema) or touches an always-pillar
path. Everything else is a leaf change. Deterministic: ast-grep + Python, no LLM.

Usage:
  skeleton.py [--repo DIR] [REF]                  print the skeleton of REF (default: working tree)
  skeleton.py --diff BASE HEAD [--repo DIR] [--md FILE] [--html FILE] [--why TEXT]
                                                  pillar delta of HEAD vs merge-base(BASE, HEAD)
Exit codes (--diff): 0 no pillar change, 1 pillar change, 2 error.

Lines:  unit <name> <dir> | edge <a> -> <b> | api <file>: <signature> | entry <file>
        dep <manifest>: <name> | schema <file> <sha8>
Config: `.pillars` at the repo root, read from BASE in --diff mode so a branch can't loosen it:
        always: <glob>, ...   changed files that always count as pillar changes
        ignore: <glob>, ...   files never scanned
        api: <glob>, ...      extra files whose public items count as interfaces
Needs `ast-grep` on PATH (pip install ast-grep-cli, or npm i -g @ast-grep/cli).
"""
import argparse, hashlib, html, json, os, re, shutil, subprocess, sys, tempfile, tomllib

BUILTIN_ALWAYS = [".pillars", "PILLARS.md", ".github/workflows/**", ".github/pillars/**", ".gitattributes",
                  "**/Dockerfile*", "infra/**", "**/migrations/**"]
BUILTIN_IGNORE = ["**/node_modules/**", "**/target/**", "**/vendor/**", "**/dist/**", "**/build/**",
                  "**/.next/**", "**/tests/**", "**/test/**", "**/__tests__/**", "**/testdata/**",
                  "**/benches/**", "**/examples/**", "**/*_test.go", "**/*.test.*", "**/*.spec.*"]
SCHEMA = ["**/*.sql", "**/*.prisma", "**/migrations/**", "**/schema.rs", "**/schema.ts", "**/schema/**/*.ts"]
SKIP_DIRS = {".git", "node_modules", "target", "vendor", "dist", "build", ".next"}


def glob_re(pattern):
    """Compile a repo-relative glob (`*`, `?`, `**`) to a regex."""
    out, i = "", 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out, i = out + "(?:.*/)?", i + 3
        elif pattern.startswith("**", i):
            out, i = out + ".*", i + 2
        elif pattern[i] == "*":
            out, i = out + "[^/]*", i + 1
        elif pattern[i] == "?":
            out, i = out + "[^/]", i + 1
        else:
            out, i = out + re.escape(pattern[i]), i + 1
    return re.compile(out + r"\Z")


def matcher(globs):
    regs = [glob_re(g) for g in globs]
    return lambda path: any(r.match(path) for r in regs)


def parse_config(text):
    cfg = {"always": [], "ignore": [], "api": []}
    for raw in (text or "").splitlines():
        line = raw.split("#", 1)[0].strip()
        if ":" not in line:
            continue
        key, val = (s.strip() for s in line.split(":", 1))
        if key in cfg:
            cfg[key] += [g.strip() for g in val.split(",") if g.strip()]
    return cfg


def git(repo, *args, binary=False):
    r = subprocess.run(["git", "-C", repo, *args], capture_output=True)
    if r.returncode != 0:
        raise SystemExit(f"skeleton: git {' '.join(args)} failed: {r.stderr.decode().strip()}")
    return r.stdout if binary else r.stdout.decode()


def git_show(repo, ref, path):
    r = subprocess.run(["git", "-C", repo, "show", f"{ref}:{path}"], capture_output=True)
    return r.stdout.decode() if r.returncode == 0 else None


def export_ref(repo, ref, dest):
    """Write every tracked regular file at REF into dest. Reads blobs directly, so
    .gitattributes export-ignore on a branch can't hide files from the gate."""
    entries = []
    for rec in git(repo, "ls-tree", "-r", "-z", "--full-tree", ref, binary=True).split(b"\0"):
        if not rec:
            continue
        meta, path = rec.split(b"\t", 1)
        mode, typ, sha = meta.split()
        if typ == b"blob" and mode != b"120000":  # skip symlinks and submodules
            entries.append((sha, path.decode()))
    r = subprocess.run(["git", "-C", repo, "cat-file", "--batch"], capture_output=True,
                       input=b"".join(sha + b"\n" for sha, _ in entries))
    if r.returncode != 0:
        raise SystemExit(f"skeleton: git cat-file failed: {r.stderr.decode().strip()}")
    out, pos = r.stdout, 0
    for _, path in entries:
        nl = out.index(b"\n", pos)
        size = int(out[pos:nl].split()[2])
        target = os.path.join(dest, path)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with open(target, "wb") as f:
            f.write(out[nl + 1:nl + 1 + size])
        pos = nl + 1 + size + 1


def list_files(root):
    files = []
    for d, dirs, names in os.walk(root):
        dirs[:] = [x for x in dirs if x not in SKIP_DIRS]
        files += [os.path.relpath(os.path.join(d, n), root).replace(os.sep, "/") for n in names]
    return sorted(files)


def ast_grep(root, rules):
    """Run inline ast-grep rules; return [(ruleId, file, text)]."""
    if shutil.which("ast-grep") is None:
        raise SystemExit("skeleton: ast-grep not found (pip install ast-grep-cli)")
    r = subprocess.run(["ast-grep", "scan", "--inline-rules", rules, "--json=stream", "."],
                       cwd=root, capture_output=True, text=True)
    if r.returncode not in (0, 1):  # a failed scan must not look like an unchanged skeleton
        raise SystemExit(f"skeleton: ast-grep failed ({r.returncode}): {r.stderr.strip()[:500]}")
    out = []
    for line in r.stdout.splitlines():
        m = json.loads(line)
        out.append((m["ruleId"], m["file"].replace(os.sep, "/").removeprefix("./"), m["text"]))
    return out


def signature(text):
    """Declaration head: text before the body or value, whitespace collapsed."""
    t = " ".join(re.sub(r"//[^\n]*|/\*.*?\*/", "", text, flags=re.S).split()).rstrip(";").strip()
    t = re.sub(r"([(\[<])\s+", r"\1", re.sub(r",?\s+([)\]>])", r"\1", t))
    if re.match(r"export\s*(\{|\*)|(pub(\([^)]*\))?\s+)?use\b", t):  # re-export lists keep their braces
        return clip(t)
    m = re.match(r"([^({]*?\b(?:const|let|var|static)\s+[^=]*?)\s*=\s*(async\s*)?(\([^=]*?\)\s*(?::\s*[^=]+?)?)\s*=>", t)
    if m:
        return f"{m.group(1)} = {m.group(2) or ''}{m.group(3)} =>"
    m = re.match(r"([^({]*?\b(?:const|let|var|static)\s+[^=]*?)\s*=(?!>)", t)
    if m:
        return m.group(1)
    m = re.search(r"\{(?!\s*\})", t)
    return clip(t[:m.start()].rstrip() if m else t)


def clip(t, limit=300):
    """Cap long signatures without losing changes past the cut: append a hash of the full text."""
    return t if len(t) <= limit else f"{t[:limit]}… #{hashlib.sha256(t.encode()).hexdigest()[:8]}"


def members(text):
    """Top-level members of the first {...} body (fields, variants, trait/interface methods)."""
    text = re.sub(r"//[^\n]*|/\*.*?\*/|#\[[^\]]*\]", "", text, flags=re.S)
    start = text.find("{")
    if start < 0:
        return []
    out, cur, depth, prev = [], "", 0, ""
    for ch in text[start + 1:]:
        if ch in "({[" or ch == "<" and prev not in "-=":
            depth += 1
        elif ch in ")}]" or ch == ">" and prev not in "-=":
            if depth == 0 and ch == "}":
                break
            depth -= 1
        if depth == 0 and ch in ",;\n":
            out.append(cur)
            cur = ""
        else:
            cur += ch
        prev = ch
    out.append(cur)
    return [signature(m) for m in out if m.strip()]


def add_api(lines, f, sig, member_filter=None, text=""):
    """Add an interface line, plus one line per public member when member_filter is given."""
    lines.add(f"api {f}: {sig}")
    if member_filter:
        for m in members(text):
            if member_filter(m):
                lines.add(f"api {f}: {item_name(sig)}.{re.sub(r'^pub(\([^)]*\))?\s+', '', m)}")


def under(path, d):
    return d in ("", ".") or path == d or path.startswith(d.rstrip("/") + "/")


def owner(path, units):
    """Deepest unit dir containing path."""
    best = None
    for name, d in units.items():
        if under(path, d) and (best is None or len(d) > len(units[best])):
            best = name
    return best


# ---------------------------------------------------------------- Rust

RUST_RULES = "\n---\n".join(
    f"id: {k}\nlanguage: rust\nrule:\n  kind: {k}" for k in
    ["function_item", "struct_item", "enum_item", "trait_item", "type_item", "const_item", "static_item", "mod_item",
     "use_declaration"])


def rust(root, files, lines, scan, extra_api):
    manifests = [f for f in files if f.endswith("Cargo.toml")]
    if not manifests:
        return
    crates, deps_of, ws_deps = {}, {}, {}
    for m in manifests:
        try:
            data = tomllib.loads(open(os.path.join(root, m)).read())
        except tomllib.TOMLDecodeError as e:
            print(f"skeleton: skipping invalid {m}: {e}", file=sys.stderr)
            continue
        d = os.path.dirname(m)
        ws_deps.update({k: (v, d) for k, v in data.get("workspace", {}).get("dependencies", {}).items()})
        if "package" in data:
            crates[data["package"]["name"]] = d
            deps_of[data["package"]["name"]] = (d, data.get("dependencies", {}))
    by_dir = {d: n for n, d in crates.items()}
    depended = set()
    for name, (d, deps) in deps_of.items():
        for dep, spec in deps.items():
            base = d
            if isinstance(spec, dict) and spec.get("workspace"):
                spec, base = ws_deps.get(dep, (spec, d))
            target = by_dir.get(os.path.normpath(os.path.join(base, spec["path"])).replace(os.sep, "/").removeprefix("./")) \
                if isinstance(spec, dict) and "path" in spec else None
            if target:
                lines.add(f"edge {name} -> {target}")
                depended.add(target)
            else:
                lines.add(f"dep {d + '/' if d else ''}Cargo.toml: {dep}")
    for dep in ws_deps:
        if not (isinstance(ws_deps[dep][0], dict) and "path" in ws_deps[dep][0]):
            lines.add(f"dep Cargo.toml: {dep}")
    for name, d in crates.items():
        lines.add(f"unit {name} {d or '.'}")
    api_dirs = [crates[n] for n in depended] or [d for d in crates.values()
                                                  if os.path.exists(os.path.join(root, d, "src/lib.rs"))]
    for rule, f, text in ast_grep(root, RUST_RULES):
        if not scan(f):
            continue
        if rule == "function_item" and re.match(r"fn main\s*\(", text) and \
                (f.endswith("src/main.rs") or "/src/bin/" in f):
            lines.add(f"entry {f}")
        in_api = any(under(f, d + "/src" if d else "src") for d in api_dirs) and \
            not f.endswith("src/main.rs") and "/src/bin/" not in f
        if (in_api or extra_api(f)) and re.match(r"pub(\s|$)", text):
            pick = {"struct_item": lambda m: True,  # every field: the struct's shape is data model
                    "enum_item": lambda m: True, "trait_item": lambda m: True}.get(rule)
            add_api(lines, f, signature(text), pick, text)


# ---------------------------------------------------------------- Go

def go_rules():
    top = lambda k, parent: (f"id: {k}\nlanguage: go\nrule:\n  kind: {k}\n  inside:\n    kind: {parent}\n"
                             f"    inside:\n      kind: source_file")
    return "\n---\n".join([
        "id: function_declaration\nlanguage: go\nrule:\n  kind: function_declaration",
        "id: method_declaration\nlanguage: go\nrule:\n  kind: method_declaration",
        "id: import_spec\nlanguage: go\nrule:\n  kind: import_spec",
        "id: package_clause\nlanguage: go\nrule:\n  kind: package_clause",
        top("type_spec", "type_declaration"), top("type_alias", "type_declaration"),
        top("const_spec", "const_declaration"),
        top("var_spec", "var_declaration")])


def go(root, files, lines, scan, extra_api):
    mods = {}
    for m in (f for f in files if f.endswith("go.mod")):
        text = open(os.path.join(root, m)).read()
        mod = re.search(r"^module\s+(\S+)", text, re.M)
        if mod:
            mods[mod.group(1)] = os.path.dirname(m)
        for req in re.findall(r"^\s*(?:require\s+)?([\w.\-]+\.[\w.\-/]+)\s+v\S+(?!.*// indirect)", text, re.M):
            lines.add(f"dep {m}: {req}")
    if not mods:
        return
    pkg = lambda f: os.path.dirname(f) or "."
    found = ast_grep(root, go_rules())
    imports, mains = set(), set()
    for rule, f, text in found:
        if not scan(f):
            continue
        if rule == "import_spec":
            path = text.strip().split()[-1].strip('"`')
            for mod, d in mods.items():
                if path == mod or path.startswith(mod + "/"):
                    target = os.path.join(d, path[len(mod):].lstrip("/")).strip("/") or "."
                    if target != pkg(f):
                        imports.add((pkg(f), target))
        if rule == "package_clause" and text.split()[-1] == "main":
            mains.add(pkg(f))
    for a, b in imports:
        lines.add(f"edge {a} -> {b}")
    api_pkgs = {b for _, b in imports}
    for rule, f, text in found:
        if not scan(f):
            continue
        if rule == "function_declaration" and re.match(r"func\s+main\s*\(", text) and pkg(f) in mains:
            lines.add(f"entry {f}")
        if pkg(f) in mains or not (pkg(f) in api_pkgs or extra_api(f)):
            continue
        if rule in ("function_declaration", "method_declaration"):
            name = re.match(r"func\s*(?:\([^)]*\)\s*)?(\w+)", text)
        elif rule in ("type_spec", "type_alias", "const_spec", "var_spec"):
            name = re.match(r"(\w+)", text)
        else:
            continue
        if name and name.group(1)[0].isupper():
            prefix = {"type_spec": "type ", "type_alias": "type ", "const_spec": "const ", "var_spec": "var "}.get(rule, "")
            head = text.split("=")[0] if rule in ("const_spec", "var_spec") else text
            exported = lambda m: m[:1].isupper()  # exported fields / interface methods
            add_api(lines, f, prefix + signature(head), exported if rule == "type_spec" else None, text)


# ---------------------------------------------------------------- TypeScript / JavaScript

TS_RULES = "\n---\n".join(
    f"id: {lang}\nlanguage: {lang}\nrule:\n  kind: export_statement\n  inside:\n    kind: program"
    for lang in ["typescript", "tsx", "javascript"])


def entry_files(pkg_dir, data, files):
    """Repo files named by package.json main/module/types/exports, with src/ fallbacks."""
    refs = []
    def walk(v):
        if isinstance(v, str):
            refs.append(v)
        elif isinstance(v, dict):
            for x in v.values():
                walk(x)
    for k in ("main", "module", "types", "exports"):
        walk(data.get(k))
    out = set()
    for r in refs:
        p = os.path.normpath(os.path.join(pkg_dir, r)).replace(os.sep, "/").removeprefix("./")
        stem = re.sub(r"\.(d\.ts|js|mjs|cjs|ts)$", "", p)
        for cand in [p, stem + ".ts", stem + ".tsx", re.sub(r"(^|/)(dist|lib|build)/", r"\1src/", stem) + ".ts"]:
            if cand in files:
                out.add(cand)
                break
    return out


def typescript(root, files, lines, scan, extra_api):
    pkgs = {}
    for m in (f for f in files if f.endswith("package.json")):
        try:
            data = json.load(open(os.path.join(root, m)))
        except (json.JSONDecodeError, UnicodeDecodeError):
            continue
        d = os.path.dirname(m)
        pkgs[data.get("name") or (d or ".")] = (d, data, m)
    if not pkgs:
        return
    depended = set()
    for name, (d, data, m) in pkgs.items():
        lines.add(f"unit {name} {d or '.'}")
        for dep in {**data.get("dependencies", {}), **data.get("peerDependencies", {})}:
            if dep in pkgs and dep != name:
                lines.add(f"edge {name} -> {dep}")
                depended.add(dep)
            else:
                lines.add(f"dep {m}: {dep}")
        bins = data.get("bin")
        for b in ([bins] if isinstance(bins, str) else list((bins or {}).values())):
            lines.add(f"entry {os.path.normpath(os.path.join(d, b)).replace(os.sep, '/')}")
    api_dirs = [pkgs[n][0] for n in depended]
    entries = set()
    if not depended:
        for d, data, _ in pkgs.values():
            entries |= entry_files(d, data, files)
    for _, f, text in ast_grep(root, TS_RULES):
        if not scan(f) or f.endswith(".d.ts") and f not in entries:
            continue
        in_api = f in entries or any(under(f, d) for d in api_dirs if d)
        if in_api or extra_api(f):
            sig = signature(text)
            shaped = re.match(r"export\s+(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?"
                              r"(interface|type|enum|const\s+enum|class)\b", sig)
            public = lambda m: not re.match(r"(private|protected)\b|#", m)
            pick = None if not shaped else public if shaped.group(1) == "class" else (lambda m: True)
            add_api(lines, f, sig, pick, text)


# ---------------------------------------------------------------- skeleton + diff

def skeleton(root, cfg):
    files = list_files(root)
    ignored = matcher(BUILTIN_IGNORE + cfg["ignore"])
    scan = lambda f: not ignored(f)
    extra_api = matcher(cfg["api"])
    lines = set()
    rust(root, files, lines, scan, extra_api)
    go(root, files, lines, scan, extra_api)
    typescript(root, files, lines, scan, extra_api)
    is_schema = matcher(SCHEMA)
    for f in files:
        if is_schema(f) and scan(f):
            digest = hashlib.sha256(open(os.path.join(root, f), "rb").read()).hexdigest()[:8]
            lines.add(f"schema {f} {digest}")
    return lines


def skeleton_at(repo, ref, cfg):
    with tempfile.TemporaryDirectory(prefix="skeleton-") as tmp:
        export_ref(repo, ref, tmp)
        return skeleton(tmp, cfg)


def kind(line):
    return line.split(" ", 1)[0]


def item_name(sig):
    m = re.search(r"\b(?:fn|struct|enum|trait|type|const|static|mod|func|class|interface|function|let|var)\s+"
                  r"(?:\([^)]*\)\s*)?(\w+)", sig)
    return m.group(1) if m else re.split(r"[:(\s=]", sig, maxsplit=1)[0]  # members: "Type.field"


def delta(repo, base, head):
    """Return (removed, added, always_paths, cfg) for head vs merge-base(base, head)."""
    mb = git(repo, "merge-base", base, head).strip()
    cfg = parse_config(git_show(repo, base, ".pillars"))
    old, new = skeleton_at(repo, mb, cfg), skeleton_at(repo, head, cfg)
    changed = [f for f in git(repo, "diff", "--name-only", "--no-renames", "-z", mb, head).split("\0") if f]
    always, ignored = matcher(BUILTIN_ALWAYS + cfg["always"]), matcher(cfg["ignore"])
    paths = sorted(f for f in changed if always(f) and not ignored(f))
    return mb, sorted(old - new), sorted(new - old), paths, new | old


# ---------------------------------------------------------------- reports

def group_api(removed, added):
    """{file: [(sign, sig)]} sorted so a changed signature's old/new rows sit together."""
    files = {}
    for sign, lines in (("-", removed), ("+", added)):
        for l in lines:
            if kind(l) == "api":
                f, sig = l[4:].split(": ", 1)
                files.setdefault(f, []).append((sign, sig))
    return {f: sorted(rows, key=lambda r: (item_name(r[1]), r[0] == "+")) for f, rows in sorted(files.items())}


def other(lines, k):
    return [l.split(" ", 1)[1] for l in lines if kind(l) == k]


def markdown(removed, added, paths):
    out = ["<!-- pillars -->", "## Pillar changes: waits for you" if (removed or added or paths)
           else "## Pillar changes: none (leaf change)"]
    api = group_api(removed, added)
    if api:
        out.append("\n### Interfaces")
        for f, rows in api.items():
            out += [f"`{f}`", "```diff", *[f"{s} {sig}" for s, sig in rows], "```"]
    for k, title in (("edge", "Module graph"), ("unit", "Modules"), ("dep", "Dependencies"),
                     ("entry", "Entry points"), ("schema", "Schema")):
        rm, ad = other(removed, k), other(added, k)
        if rm or ad:
            out += [f"\n### {title}", "```diff", *[f"- {x}" for x in rm], *[f"+ {x}" for x in ad], "```"]
    if paths:
        out += ["\n### Always-pillar paths touched", *[f"- `{p}`" for p in paths]]
    return "\n".join(out) + "\n"


CSS = """
:root{--_bg:var(--card,#fff);--_fg:var(--foreground,#1a1a1a);--_mut:var(--muted-foreground,#6b6b6b);
--_bd:var(--border,#e2e2e2);--_sec:var(--secondary,#f4f4f5);--_warn:var(--warning,#d97706);
--_del:var(--destructive-surface,#fde8e8);--_add:color-mix(in srgb,var(--success,#16a34a) 15%,transparent);
--_r:var(--radius,8px);--_mono:var(--font-mono,ui-monospace,SFMono-Regular,Menlo,monospace)}
@media (prefers-color-scheme:dark){:root{--_bg:var(--card,#18181b);--_fg:var(--foreground,#ececec);
--_mut:var(--muted-foreground,#a1a1aa);--_bd:var(--border,#2e2e33);--_sec:var(--secondary,#232328);--_del:var(--destructive-surface,#3b1517)}}
body{color:var(--_fg);font-family:var(--font-sans,system-ui,sans-serif);max-width:900px;margin:0 auto}
.wrap{display:grid;gap:16px}.meta{color:var(--_mut);font-size:13px}h2{font-size:15px;margin:4px 0 0}
.box{background:var(--_bg);border:1px solid var(--_bd);border-radius:var(--_r);padding:16px;line-height:1.5}
.graph svg{width:100%;height:auto;display:block}.node rect{fill:var(--_sec);stroke:var(--_bd)}
.node text{fill:var(--_fg);font:12px var(--_mono)}.node.hot rect{stroke:var(--_warn);stroke-width:2}
.edge{stroke:var(--_mut);stroke-width:1.5;fill:none}.edge.hot{stroke:var(--_warn);stroke-width:2.5}
.edge.gone{stroke-dasharray:5 4;opacity:.6}.card{border:1px solid var(--_bd);border-radius:var(--_r);overflow:hidden}
.card .head{padding:8px 16px;background:var(--_sec);font:12px var(--_mono);color:var(--_mut)}
.line{padding:6px 16px;font:13px var(--_mono);overflow-x:auto;white-space:pre}.del{background:var(--_del)}
.add{background:var(--_add)}.row{display:flex;gap:8px;flex-wrap:wrap}
.pill{font:12px var(--_mono);padding:4px 10px;border-radius:999px;border:1px solid var(--_bd);color:var(--_mut)}
.pill.hot{border-color:var(--_warn);color:var(--_fg)}
"""


def graph_svg(all_lines, removed, added):
    """Layered SVG of the module graph; dependents on the left, dependencies on the right."""
    edges = {tuple(l[5:].split(" -> ")) for l in all_lines if kind(l) == "edge"}
    units = {l.split(" ")[1]: l.split(" ")[2] for l in all_lines if kind(l) == "unit"}
    new_e = {tuple(l[5:].split(" -> ")) for l in added if kind(l) == "edge"}
    gone_e = {tuple(l[5:].split(" -> ")) for l in removed if kind(l) == "edge"}
    nodes = {n for e in edges for n in e} | set(units)
    hot = set()
    for l in removed + added:
        if kind(l) == "api":
            f = l[4:].split(": ", 1)[0]
            hot.add(owner(f, units) or (os.path.dirname(f) or "."))
    hot |= {n for e in new_e | gone_e for n in e}
    if len(nodes) > 14 and hot:  # big graphs: only what changed and its neighbours
        keep = set(hot) | {n for a, b in edges if a in hot or b in hot for n in (a, b)}
        nodes, edges = keep, {e for e in edges if e[0] in keep and e[1] in keep}
    return layout_svg(nodes, edges, hot, new_e, gone_e)


def layout_svg(nodes, edges, hot=(), new_e=(), gone_e=(), labels=None):
    """Layered SVG of a directed graph: sources on the left, arrows point right. Also used by render.py."""
    labels = labels or {}
    if len(nodes) < 2:
        return ""
    depth = {n: 0 for n in nodes}
    for _ in range(len(nodes)):
        for a, b in edges:
            depth[b] = max(depth[b], depth[a] + 1) if depth[a] + 1 < len(nodes) else depth[b]
    cols = {}
    for n in sorted(nodes):
        cols.setdefault(depth[n], []).append(n)
    W, nw, nh, gap = 700, 130, 32, 22
    colw = (W - nw - 20) / max(1, max(cols))
    H = max(len(c) for c in cols.values()) * (nh + gap) + gap + 40  # headroom for arcs
    pos = {}
    for d, ns in cols.items():
        top = 40 + (H - 40 - len(ns) * (nh + gap) + gap) / 2
        for i, n in enumerate(ns):
            pos[n] = (10 + d * colw, top + i * (nh + gap))
    svg = [f'<svg viewBox="0 0 {W} {H}"><defs><marker id="a" viewBox="0 0 8 8" refX="8" refY="4" '
           'markerWidth="7" markerHeight="7" orient="auto"><path d="M0,0 L8,4 L0,8z" fill="currentColor"/></marker></defs>']
    for a, b in sorted(edges):
        (x1, y1), (x2, y2) = pos[a], pos[b]
        x1, y1, x2, y2 = x1 + nw, y1 + nh / 2, x2, y2 + nh / 2
        cls = "edge hot" if (a, b) in new_e else "edge gone" if (a, b) in gone_e else "edge"
        mid = (x1 + x2) / 2
        if depth[b] - depth[a] > 1:  # skips a column: arc over the top instead of through boxes
            d = f"M{x1:.0f},{y1:.0f} C{x1 + 80:.0f},4 {x2 - 80:.0f},4 {x2:.0f},{y2:.0f}"
        else:
            d = f"M{x1:.0f},{y1:.0f} C{mid:.0f},{y1:.0f} {mid:.0f},{y2:.0f} {x2:.0f},{y2:.0f}"
        color = "var(--_warn)" if (a, b) in new_e else "var(--_mut)"
        svg.append(f'<path class="{cls}" style="color:{color}" marker-end="url(#a)" d="{d}"/>')
    for n, (x, y) in pos.items():
        text = labels.get(n, n)
        label = text if len(text) <= 16 else "…" + text[-15:]
        svg.append(f'<g class="node{" hot" if n in hot else ""}"><title>{html.escape(n)}</title>'
                   f'<rect x="{x:.0f}" y="{y:.0f}" width="{nw}" height="{nh}" rx="6"/>'
                   f'<text x="{x + nw / 2:.0f}" y="{y + nh / 2 + 4:.0f}" text-anchor="middle">{html.escape(label)}</text></g>')
    return "".join(svg) + "</svg>"


def html_report(title, removed, added, paths, all_lines, why, repo, mb, head):
    e = html.escape
    body = [f'<div class="meta">{e(title)} · gate: <strong>{"waits for you" if removed or added or paths else "leaf change"}</strong></div>']
    if why:
        body.append(f'<div class="box"><strong>Why</strong>: {e(why)}</div>')
    g = graph_svg(all_lines, removed, added)
    if g:
        body.append('<h2>Module graph <span class="meta">(arrow = depends on; highlighted = changed)</span></h2>'
                    f'<div class="box graph">{g}</div>')
    api = group_api(removed, added)
    if api:
        body.append("<h2>Interfaces</h2>")
        for f, rows in api.items():
            body.append(f'<div class="card"><div class="head">{e(f)}</div>' + "".join(
                f'<div class="line {"del" if s == "-" else "add"}">{s} {e(sig)}</div>' for s, sig in rows) + "</div>")
    schema = sorted({l.split(" ")[1] for l in removed + added if kind(l) == "schema"})
    if schema:
        diff = git(repo, "diff", mb, head, "--", *schema)
        rows = diff.splitlines()[:120]
        body.append('<h2>Schema</h2><div class="card">' + "".join(
            f'<div class="line {"del" if r.startswith("-") and not r.startswith("---") else "add" if r.startswith("+") and not r.startswith("+++") else ""}">{e(r)}</div>'
            for r in rows) + "</div>")
    pills = []
    for k, label in (("dep", "dep"), ("entry", "entry"), ("unit", "module")):
        pills += [f'<span class="pill hot">- {label} {e(x)}</span>' for x in other(removed, k)]
        pills += [f'<span class="pill hot">+ {label} {e(x)}</span>' for x in other(added, k)]
    pills += [f'<span class="pill hot">always-pillar: {e(p)}</span>' for p in paths]
    if pills:
        body.append('<h2>Stack and paths</h2><div class="row">' + "".join(pills) + "</div>")
    return (f'<!doctype html><html><head><meta charset="utf-8"><title>{e(title)}</title><style>{CSS}</style></head>'
            f'<body><div class="wrap">{"".join(body)}</div></body></html>')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("ref", nargs="?")
    p.add_argument("--repo", default=".")
    p.add_argument("--diff", nargs=2, metavar=("BASE", "HEAD"))
    p.add_argument("--md")
    p.add_argument("--html")
    p.add_argument("--why", default="")
    a = p.parse_args()
    repo = os.path.abspath(a.repo)
    if not a.diff:
        cfg = parse_config(git_show(repo, a.ref, ".pillars") if a.ref else
                           (open(os.path.join(repo, ".pillars")).read() if os.path.exists(os.path.join(repo, ".pillars")) else ""))
        print("\n".join(sorted(skeleton_at(repo, a.ref, cfg) if a.ref else skeleton(repo, cfg))))
        return 0
    base, head = a.diff
    mb, removed, added, paths, all_lines = delta(repo, base, head)
    report = markdown(removed, added, paths)
    if a.md:
        open(a.md, "w").write(report)
    if a.html:
        title = f"{os.path.basename(repo)} · {git(repo, 'rev-parse', '--short', head).strip()} vs {base}"
        open(a.html, "w").write(html_report(title, removed, added, paths, all_lines, a.why, repo, mb, head))
    if not a.md:
        sys.stdout.write(report)
    return 1 if (removed or added or paths) else 0


if __name__ == "__main__":
    try:
        code = main()
    except SystemExit as e:  # our own fatal errors carry a message
        if isinstance(e.code, str):
            print(e.code, file=sys.stderr)
            sys.exit(2)
        raise
    except Exception as e:  # a crash must never read as "pillar change" (exit 1)
        print(f"skeleton: crashed: {e!r}", file=sys.stderr)
        sys.exit(2)
    sys.exit(code)
