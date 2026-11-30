#!/usr/bin/env python3
"""Regenerate or check the SyncTeX golden corpus.

    python3 Tools/synctex-corpus.py            # rewrite golden.txt + main.synctex.gz
    python3 Tools/synctex-corpus.py --check    # rebuild, exit 1 if the CLI disagrees
    python3 Tools/synctex-corpus.py --out DIR  # write this host's goldens to DIR/<doc>
                                               # (replay: PITEX_SYNCTEX_CORPUS=DIR)

Each Fixtures/synctex/corpus/<doc> is built in /tmp/pitex-synctex-corpus/<doc>
(fixed, so the absolute Input paths recorded in the .synctex are stable) and
queried with the real `synctex` CLI. golden.txt holds, per query, the CLI's
stdout from "SyncTeX result begin" through "SyncTeX result end".
"""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import gzip
import shutil
import subprocess
import sys

REPO = Path(__file__).resolve().parent.parent
CORPUS = REPO / "Fixtures/synctex/corpus"
BUILD = Path("/tmp/pitex-synctex-corpus")
ENGINES = {"xelatex-unicode": "xelatex"}  # default pdflatex
GENERATED = {"golden.txt", "main.synctex.gz"}
XS = range(0, 601, 50)
YS = range(0, 851, 50)
OFF_GRID = [(123.25, 456.5), (301.75, 77.125), (72.5, 700.375)]
SYNCTEX = shutil.which("synctex") or "synctex"


def number(value):
    """Rust f64 Display: 150 -> '150', 123.25 -> '123.25'."""
    return str(int(value)) if value == int(value) else repr(value)


def result_block(stdout):
    begin = stdout.find("SyncTeX result begin\n")
    if begin < 0:
        return ""
    end = stdout.rindex("SyncTeX result end\n") + len("SyncTeX result end\n")
    return stdout[begin:end]


def build(doc):
    work = BUILD / doc
    shutil.rmtree(work, ignore_errors=True)
    shutil.copytree(CORPUS / doc, work, ignore=lambda _, names: [n for n in names if n in GENERATED])
    engine = ENGINES.get(doc, "pdflatex")
    for _ in range(2):  # second pass settles refs
        run = subprocess.run([engine, "-synctex=1", "-interaction=nonstopmode", "main.tex"],
                             cwd=work, capture_output=True)
        if run.returncode != 0:
            sys.exit(f"{doc}: {engine} failed\n{run.stdout.decode(errors='replace')[-2000:]}")
    return work


def query_plan(work):
    text = gzip.decompress((work / "main.synctex.gz").read_bytes()).decode("utf-8")
    pages = sum(1 for line in text.splitlines() if line.startswith("{"))
    inputs = []
    for line in text.splitlines():
        if line.startswith("Input:"):
            path = line.split(":", 2)[2]
            if not path.startswith("/usr/") and path not in inputs:
                inputs.append(path)
    plan = []
    for path in inputs:
        file = work / path
        count = len(file.read_text(encoding="utf-8").splitlines()) if file.is_file() else 0
        for number_ in range(1, count + 4):
            plan.append(("view", number_, 0, path))
            if number_ % 7 == 0:
                plan.append(("view", number_, 5, path))
    for page in range(1, pages + 1):
        plan += [("edit", page, x, y) for x in XS for y in YS]
        plan += [("edit", page, x, y) for x, y in OFF_GRID]
    return pages, plan


def run_query(work, query):
    if query[0] == "view":
        _, line, column, path = query
        header = f"@view {line} {column} {path}\n"
        args = [SYNCTEX, "view", "-i", f"{line}:{column}:{path}", "-o", "main.pdf"]
    else:
        _, page, x, y = query
        header = f"@edit {page} {number(x)} {number(y)}\n"
        args = [SYNCTEX, "edit", "-o", f"{page}:{number(x)}:{number(y)}:main.pdf"]
    out = subprocess.run(args, cwd=work, capture_output=True, check=True, env={"LC_ALL": "C"})
    return header + result_block(out.stdout.decode("utf-8"))


def golden(doc):
    work = build(doc)
    pages, plan = query_plan(work)
    with ThreadPoolExecutor(16) as pool:
        records = list(pool.map(lambda q: run_query(work, q), plan))
    views = sum(1 for q in plan if q[0] == "view")
    text = "pitex-synctex-golden 1\noutput main.pdf\n" + "".join(records)
    return work, text, f"{doc}: {pages} pages, {views} view + {len(plan) - views} edit queries, {len(text.encode())} bytes"


def main():
    args = sys.argv[1:]
    check = args == ["--check"]
    out = Path(args[1]) if len(args) == 2 and args[0] == "--out" else None
    if not (args in ([], ["--check"]) or out):
        sys.exit(__doc__)
    banner = subprocess.run([SYNCTEX], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True).stdout.splitlines()
    print("# synctex CLI: " + next((l for l in banner if "version" in l), "unknown version"))
    failed = False
    for doc in sorted(p.name for p in CORPUS.iterdir() if p.is_dir()):
        work, text, summary = golden(doc)
        target = (out or CORPUS) / doc / "golden.txt"
        if check:
            same = target.read_bytes() == text.encode()
            failed |= not same
            print(("ok   " if same else "DIFF ") + summary)
        else:
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(text.encode())
            shutil.copyfile(work / "main.synctex.gz", target.parent / "main.synctex.gz")
            print("wrote " + summary)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
