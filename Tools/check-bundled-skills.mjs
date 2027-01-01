#!/usr/bin/env node
// Verify real helper behavior and the source/payload inventory.
import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { readFile, readdir, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const repo = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const index = process.argv.indexOf('--package-root');
const root = index < 0 ? join(repo, 'Mac/Resources/PitexAgent') : resolve(process.argv[index + 1]);
const names = ['citation-management', 'humanizer', 'latex-compile', 'latex-doctor', 'scientific-writing', 'scispace', 'submission-preflight', 'texlive-runtime-installer'].sort();
assert.deepEqual((await readdir(join(root, 'skills'), { withFileTypes: true })).filter(e => e.isDirectory()).map(e => e.name).sort(), names);
for (const name of names) {
  const text = await readFile(join(root, 'skills', name, 'SKILL.md'), 'utf8');
  assert.match(text, new RegExp(`^---\\r?\\n[\\s\\S]*?^name: ${name}$`, 'm'));
}
const notices = JSON.parse(await readFile(join(root, 'NOTICE-PROVENANCE.json'), 'utf8'));
assert.deepEqual(notices.components.map(c => c.name).sort(), ['@anthropic-ai/claude-agent-sdk', '@earendil-works/pi-coding-agent', 'humanizer', 't3code']);
const indexText = await readFile(join(root, 'THIRD-PARTY-NOTICES.md'), 'utf8');
for (const component of notices.components) {
  const bytes = await readFile(join(root, component.licenseFile));
  const expectedLicense = component.name === '@anthropic-ai/claude-agent-sdk' ? 'LicenseRef-Anthropic' : 'MIT';
  assert.equal(component.license, expectedLicense);
  assert.ok(bytes.toString('utf8').includes(component.copyright), component.name);
  assert.equal(createHash('sha256').update(bytes).digest('hex'), component.licenseSha256, `${component.name} upstream notice changed`);
  assert.ok(indexText.includes(component.copyright), component.name);
}
const provenance = JSON.parse(await readFile(join(root, 'SKILL-PROVENANCE.json'), 'utf8'));
assert.equal(provenance.license, 'MIT');
for (const [name, skill] of Object.entries(provenance.skills)) {
  assert.match(await readFile(join(root, 'skills', name, 'LICENSE.md'), 'utf8'), /MIT License/);
  for (const [relative, checksum] of Object.entries(skill.upstreamFiles)) {
    const bytes = await readFile(join(root, 'skills', name, relative));
    if (!skill.adaptedFiles.includes(relative)) assert.equal(createHash('sha256').update(bytes).digest('hex'), checksum, `${name}/${relative} changed without attribution`);
  }
}
// R20D-08: no documented command writes to a file that is there already.
const citation = join(root, 'skills/citation-management');
for (const relative of ['SKILL.md', 'assets/citation_checklist.md', ...(await readdir(join(citation, 'references'))).map(name => `references/${name}`)]) {
  const text = (await readFile(join(citation, relative), 'utf8')).replace(/\\\r?\n/g, ' ');
  assert.doesNotMatch(text, />>\s*\S+\.bib/, relative);
  const written = new Set();
  for (const [, script, file, append] of text.matchAll(/scripts\/(\w+\.py)[^\n]*?--(?:output|report) (\S+)( --append)?/g)) {
    assert.ok(append || !(written.has(file) || ['references.bib', 'refs.bib'].includes(file)), `${relative}: ${script} writes ${file}`);
    written.add(file);
  }
}
const { normalizeDOI, lookupDOI, toBibTeX } = await import(pathToFileURL(join(root, 'skills/citation-management/scripts/doi_metadata.mjs')));
assert.equal(normalizeDOI('https://doi.org/10.1038/NPHYS1170'), '10.1038/nphys1170');
assert.throws(() => normalizeDOI('javascript:alert(1)'));
const paper = { DOI: '10.1038/nphys1170', type: 'article-journal', author: [{ family: 'A&B', given: 'Jane' }], title: 'DNA & 50%', issued: { 'date-parts': [[2020]] } };
const requests = [];
assert.equal((await lookupDOI(paper.DOI, async url => { requests.push(url); if (url.includes('doi.org')) return { DOI: '10.1111/wrong' }; return { message: paper }; })).DOI, paper.DOI);
assert.equal(requests.length, 2);
await assert.rejects(lookupDOI(paper.DOI, async () => ({ message: { DOI: '10.1111/wrong' } })));
const bib = toBibTeX(paper);
assert.ok(bib.includes('A\\&B, Jane'));
assert.ok(!bib.includes('textbackslash'));
assert.ok(bib.includes('title = {{DNA \\& 50\\%}}'));

// R19M-49: conference/book types, unescaped DOI/URL, HTML entities/tags, group authors.
const bookBib = toBibTeX({ type: 'book', DOI: '10.1007/978-0-387-84858-7', title: 'The Elements', author: [{ family: 'Hastie', given: 'Trevor' }], 'container-title': 'Springer Series in Statistics', publisher: 'Springer New York', issued: { 'date-parts': [[2009]] } });
assert.match(bookBib, /^@book\{/);
assert.ok(bookBib.includes('series = {Springer Series in Statistics}'));
assert.ok(bookBib.includes('publisher = {Springer New York}'));
const confBib = toBibTeX({ type: 'paper-conference', DOI: '10.1007/978-3-319-24574-4_28', title: 'The <i>Gaia</i> &amp; U-Net', author: [{ name: 'The RECOVERY Collaborative Group' }], 'container-title': 'Medical Image Computing 2015', publisher: 'Springer', URL: 'https://example.org/a_b', issued: { 'date-parts': [[2015]] } });
assert.match(confBib, /^@inproceedings\{/);
assert.ok(confBib.includes('booktitle = {Medical Image Computing 2015}'));
assert.ok(confBib.includes('author = {{The RECOVERY Collaborative Group}}'));
assert.ok(confBib.includes('title = {{The \\emph{Gaia} \\& U-Net}}'));
assert.ok(confBib.includes('doi = {10.1007/978-3-319-24574-4_28}'));
assert.ok(confBib.includes('url = {https://example.org/a_b}'));

const { inspectProject } = await import(pathToFileURL(join(root, 'skills/submission-preflight/scripts/preflight.mjs')));
const work = await mkdtemp(join(tmpdir(), 'pitex-skills-한글-'));
try {
  await mkdir(join(work, 'chapters'));
  await writeFile(join(work, 'main.tex'), '\\documentclass{article}\n% \\input{missing-comment}\n\\input{chapters/body}\n\\bibliography{refs}\n\\begin{document}\\ref{good} \\cite{valid}\\end{document}\n');
  await writeFile(join(work, 'chapters/body.tex'), '\\label{good}\n\\begin{verbatim}\\ref{not-a-reference}\\end{verbatim}\n\\verb|\\cite{not-a-citation}|');
  await writeFile(join(work, 'refs.bib'), '@article{valid, title={DNA}, author={Author}, year={2020}}');
  const original = await readFile(join(work, 'main.tex'), 'utf8');
  const clean = await inspectProject(work);
  assert.equal(clean.findings.length, 0);
  assert.equal(clean.checkedSources.length, 2);
  assert.ok(clean.manualChecks.length > 0);
  await writeFile(join(work, 'chapters/body.tex'), '\\label{good}\\label{good}\\Cref{missing}\\citep{absent}\\input{lost}\\includegraphics{missing-figure}');
  await writeFile(join(work, 'main.log'), '! Undefined control sequence.\nOverfull \\hbox (1pt too wide)\n');
  const issues = await inspectProject(work);
  for (const code of ['duplicate-label', 'unresolved-reference', 'unresolved-citation', 'missing-source', 'missing-figure', 'compile-error', 'compile-warning']) assert.ok(issues.findings.some(f => f.code === code), code);
  assert.equal(issues.status, 'blockers-found');
  assert.equal(await readFile(join(work, 'main.tex'), 'utf8'), original);
  await assert.rejects(inspectProject(work, '../outside.tex'));

  // R19M-48: main-dir resolution, dotted basenames, comment env, and text after \end{document}.
  const r48 = join(work, 'r48');
  await mkdir(join(r48, 'paper/sections'), { recursive: true });
  await writeFile(join(r48, 'paper/main.tex'), '\\documentclass{article}\n\\begin{document}\n\\input{sections/2.1-methods}\n\\includegraphics{fig.v2}\n\\begin{comment}\\input{ignored-comment}\\end{comment}\n\\end{document}\n\\input{after-end}\n');
  await writeFile(join(r48, 'paper/sections/2.1-methods.tex'), '\\input{sections/part2}\n');
  await writeFile(join(r48, 'paper/sections/part2.tex'), 'ok\n');
  await writeFile(join(r48, 'paper/fig.v2.pdf'), '%PDF-1.4\n');
  const r48Clean = await inspectProject(r48, 'paper/main.tex');
  assert.equal(r48Clean.findings.length, 0);
  await writeFile(join(r48, 'paper/sections/2.1-methods.tex'), '\\input{part2}\n');
  const r48Missing = await inspectProject(r48, 'paper/main.tex');
  assert.ok(r48Missing.findings.some(f => f.code === 'missing-source'));

  // Python skill regression checks (R19M-46, 47, 50, 51, 52, 53, 55, 56, 57, 58).
  const python = ['python3', 'python'].find(cmd => spawnSync(cmd, ['--version'], { stdio: 'ignore' }).status === 0);
  if (python) {
    const pyScript = `
import io, json, os, shutil, subprocess, sys, tempfile, types
from pathlib import Path

skills = Path(sys.argv[1])
work = Path(sys.argv[2])

# Stub requests for offline validation/extraction tests.
req = types.ModuleType('requests')
req.exceptions = types.SimpleNamespace(RequestException=Exception, Timeout=Exception)
class _DummySession:
    def __init__(self): self.headers = {}
req.Session = _DummySession
sys.modules['requests'] = req

sys.path.insert(0, str(skills / 'citation-management/scripts'))
import _common, format_bibtex, validate_citations, extract_metadata, search_pubmed, search_openalex

# R19M-46: preserve inter-entry note, hyphenated type, first duplicate field.
bib46 = (
    '% note before zhang\\n'
    '@online-video{v, author = {Lee, K.}, title = {First}, title = {Second}, year = {2021}}\\n'
    '@inproceedings{zhang, author = {Zhang, W.}, title = {Fast}, crossref = {conf}}\\n'
    '@proceedings{conf, title = {Fast Conf}, booktitle = {Proc}, year = {2020}}\\n'
)
p46 = work / 'r46.bib'
p46.write_text(bib46, encoding='utf-8')
fmt = format_bibtex.BibTeXFormatter()
out46 = fmt.format_file(str(p46))
assert 'note before zhang' in out46
assert '@online-video{v,' in out46
assert out46.index('{First}') < out46.index('{Second}')  # BibTeX reads the first, nothing is deleted

# R19M-47: crossref targets stay after referencing entries on --sort and update on --rekey.
sorted47 = fmt.format_file(str(p46), sort_by='key')
assert sorted47.index('@inproceedings{zhang,') < sorted47.index('@proceedings{conf,')
rekeyed47 = fmt.format_file(str(p46), rekey=True)
_, entries47 = _common.parse_bibtex_document(rekeyed47)
conf_key = next(e['key'] for e in entries47 if e['type'] == 'proceedings')
zhang_crossref = next(e['fields']['crossref'] for e in entries47 if e['type'] == 'inproceedings')
assert zhang_crossref == conf_key

# R19M-52: optional args, biblatex cite commands, @key restricted to Markdown.
tex52 = work / 'r52.tex'
tex52.write_text(r'\\makeatletter\\@ifundefined{x}{}{}\\makeatother \\cite[Ch.~2]{missing} \\parencite[p.~3]{smith}', encoding='utf-8')
val = validate_citations.CitationValidator()
cited52 = set(val.parse_manuscript_citations(str(tex52)))
assert cited52 == {'missing', 'smith'}, cited52

# R19M-55 & R19M-57: PubMed XPath, group authors, arXiv numbered conference, TeX escaping.
xml_bytes = b'''<PubmedArticleSet><PubmedArticle><MedlineCitation><PMID>1</PMID><Article>
<Journal><JournalIssue><Year>2022</Year></JournalIssue><Title>Cell &amp; bioscience</Title></Journal>
<ArticleTitle>The <i>Gaia</i> mission.</ArticleTitle>
<AuthorList><Author><CollectiveName>RECOVERY Group</CollectiveName></Author></AuthorList>
</Article></MedlineCitation><PubmedData><ArticleIdList><ArticleId IdType="pubmed">1</ArticleId></ArticleIdList>
<ReferenceList><Reference><ArticleIdList><ArticleId IdType="doi">10.9999/cited</ArticleId></ArticleIdList></Reference></ReferenceList>
</PubmedData></PubmedArticle></PubmedArticleSet>'''
import xml.etree.ElementTree as ET
pm = search_pubmed.PubMedSearcher()
pm_rec = pm._extract_metadata_from_xml(ET.fromstring(xml_bytes).find('.//PubmedArticle'))
assert pm_rec['doi'] is None
pm_bib = pm.metadata_to_bibtex(pm_rec)
assert '{RECOVERY Group}' in pm_bib
assert r'Cell \\& bioscience' in pm_bib
ext = extract_metadata.MetadataExtractor()
assert ext._journal_from_arxiv_ref('Proceedings of the 36th International Conference on Machine Learning, 2019') == 'Proceedings of the 36th International Conference on Machine Learning'
assert ext._journal_from_arxiv_ref('Nature 596, 583-589 (2021)') == 'Nature'
assert ext._format_authors_crossref([{'name': 'The RECOVERY Collaborative Group'}]) == '{The RECOVERY Collaborative Group}'
assert _common.escape_tex_text('The <i>Gaia</i> &amp; $x_1$') == r'The \\emph{Gaia} \\& $x_1$'

# R19M-56: CJK hashed keys, title-checked deduplication, suffix z -> aa.
k1 = _common.citation_key('김하나', '2018', '딥러닝 기반의 영상 분류')
k2 = _common.citation_key('이두리', '2018', '딥러닝 소개와 적용 사례')
assert k1 != k2
assert format_bibtex._key_suffix(25) == 'z' and format_bibtex._key_suffix(26) == 'aa'
dup_entries = [
    {'type': 'article', 'key': 'same', 'fields': {'title': 'Alpha'}, 'expr_fields': set()},
    {'type': 'article', 'key': 'same', 'fields': {'title': 'Beta'}, 'expr_fields': set()},
    {'type': 'article', 'key': 'same', 'fields': {'title': 'Alpha'}, 'expr_fields': set()},
]
deduped = fmt.deduplicate_entries(dup_entries)
assert len(deduped) == 2 and deduped[0]['key'] != deduped[1]['key']

# Round 20: the citation scripts never lose or silently change the author's bibliography.
import doi_to_bibtex, search_google_scholar
def run(module, *args):
    streams = sys.argv, sys.stdout, sys.stderr
    sys.argv, sys.stdout, sys.stderr = [module.__name__, *map(str, args)], io.StringIO(), io.StringIO()
    code = 0
    try:
        module.main()
    except SystemExit as error:
        code = error.code if isinstance(error.code, int) else 1
        if isinstance(error.code, str): print(error.code, file=sys.stderr)
    finally:
        output, errors = sys.stdout.getvalue(), sys.stderr.getvalue()
        sys.argv, sys.stdout, sys.stderr = streams
    return code, output, errors
r20 = work / 'r20'
r20.mkdir()
bib20 = r20 / 'refs.bib'
def formatted(text, *options):
    bib20.write_text(text, encoding='utf-8')
    code, _, errors = run(format_bibtex, bib20, '--in-place', *options)
    assert code == 0, errors
    return bib20.read_text(encoding='utf-8'), errors
A, Z = '@article{a, title={First paper}, year={2001}}\\n', '@article{z, title={Last paper}, year={1999}}\\n'

# R20D-06: an entry without a key stays as it is, at its place.
for keyless in ('@article{title={Lost paper}, author={C, D}}', '@misc{, title={Lost note}}'):
    out, errors = formatted(Z + keyless + '\\n' + A)
    assert out.index('{z,') < out.index(keyless) < out.index('{a,') and 'line 2' in errors, out
    for options in (['--sort', 'key'], ['--deduplicate'], ['--rekey', '--deduplicate', '--sort', 'year']):
        assert keyless in formatted(Z + keyless + '\\n' + A, *options)[0], options

# R20D-07: every field name BibTeX reads is kept as spelled; what it cannot read stays verbatim.
out, errors = formatted('@article{k, 국문제목={한글 제목}, Ärger={x}, a/B={y}, title={T}}\\n')
assert all(field in out for field in ('국문제목', 'Ärger', 'a/B', '한글 제목')) and 'Warning' not in errors, out
for raw in ('@article{k, author={C, D}, 2nd-Title={Second}, title={T}}', '@article{k, title={T}, pages=12-15, note={N}}',
            '@article{k, % a note\\n  title={T}}', '%@article{k,\\n%  title={T}\\n%}'):
    out, errors = formatted(A + raw + '\\n')
    assert raw in out and 'kept unchanged' in errors, out
out, _ = formatted('@string{m = "One"}\\n@article(p, title={a) b}, journal=m, year=2000)\\n@string{m = "Two"}\\n@comment{c}\\n' + Z)
assert '{a) b}' in out and out.index('"One"') < out.index('{p,') < out.index('"Two"') < out.index('@comment{c}') < out.index('{z,'), out
out, errors = formatted('@string{m = "One"}\\n' + Z + '@string{m = "Two"}\\n' + A, '--sort', 'key')
assert out.index('"One"') < out.index('{z,') < out.index('"Two"') < out.index('{a,') and 'not sorted' in errors, out
assert formatted('\\ufeff' + Z + A, '--sort', 'key')[0].startswith('\\ufeff@article{a,')
for data in (b'@article{a, title={caf' + bytes([0xe9]) + b'}}', b'@article{a, title={open}'):
    bib20.write_bytes(data)
    run(format_bibtex, bib20, '--in-place')
    assert bib20.read_bytes() == data

# R20D-08: an existing file is refused before any lookup (the requests stub cannot fetch); only --append adds to it.
commands = [(doi_to_bibtex, ['10.1000/x']), (extract_metadata, ['--doi', '10.1000/x']), (search_pubmed, ['q']),
            (search_openalex, ['q']), (search_google_scholar, ['q'])]
for module, args in commands:
    bib20.write_text(A, encoding='utf-8')
    code, _, errors = run(module, *args, '--output', bib20)
    assert code and 'output already exists; refusing to overwrite' in errors and bib20.read_text(encoding='utf-8') == A, module
    assert run(module, *args, '--append')[0] and run(module, *args, '--format', 'json', '--output', bib20, '--append')[0]
for module, option in ((validate_citations, '--report'), (format_bibtex, '--output')):
    code, _, errors = run(module, bib20, option, bib20)
    assert code and 'refusing to overwrite' in errors and bib20.read_text(encoding='utf-8') == A, module
assert run(format_bibtex, bib20, '--output', r20 / 'new.bib')[0] == 0 and (r20 / 'new.bib').is_file()
lookups = []
def lookup(self, doi):
    lookups.append(doi)
    return '@misc{new,\\n  title = {New}\\n}'
doi_to_bibtex.DOIConverter.doi_to_bibtex = lookup
def append():
    return run(doi_to_bibtex, '10.1000/x', '--output', bib20, '--append')
bib20.write_bytes(b'@misc{old, title={O}}\\r\\n% last line')
assert append()[0] == 0
assert bib20.read_bytes() == b'@misc{old, title={O}}\\r\\n% last line\\r\\n\\r\\n@misc{new,\\r\\n  title = {New}\\r\\n}\\r\\n'
lookups.clear()
for data in (b'@misc{old, title={open}', b'@misc{old, title={' + bytes([0xe9]) + b'}}'):
    bib20.write_bytes(data)
    assert append()[0] and bib20.read_bytes() == data and not lookups
bib20.unlink()
assert append()[0] == 0 and '@misc{new,' in bib20.read_text(encoding='utf-8')

# R20D-09: a failed write leaves the old file and no temporary one; mode and symbolic link stay.
real_fsync, names = os.fsync, sorted(os.listdir(r20))
def full_disk(_): raise OSError(28, 'No space left on device')
bib20.write_text(A, encoding='utf-8')
os.fsync = full_disk
try:
    assert run(format_bibtex, bib20, '--in-place')[0] == 1 and append()[0] == 1
finally:
    os.fsync = real_fsync
assert bib20.read_text(encoding='utf-8') == A and sorted(os.listdir(r20)) == names
if os.name != 'nt':
    os.chmod(bib20, 0o640)
    link = r20 / 'link.bib'
    link.symlink_to('refs.bib')
    assert run(format_bibtex, link, '--in-place')[0] == 0
    assert link.is_symlink() and 'title = {First paper}' in bib20.read_text(encoding='utf-8')
    assert bib20.stat().st_mode & 0o777 == 0o640

# R20D-20 and R20D-21: author separators only outside braces and entities; end pages only grow.
for author, expected in (
    ('M&#252;ller, A. and AT&amp;T', 'Müller, A. and AT\\\\&T'), ('{Foo; Bar Collaboration} and B, A.', '{Foo; Bar Collaboration} and B, A.'),
    ('Foo, A.; Bar, B.;', 'Foo, A. and Bar, B.'), ('Foo, A.;Bar, B. & Baz, C.', 'Foo, A. and Bar, B. and Baz, C.'),
    ('AT\\\\&T; Doe, J.', 'AT\\\\&T and Doe, J.'), ('{Smith &amp; Sons}', '{Smith \\\\& Sons}'), ('Foo, A. &amp; Bar, B.', 'Foo, A. and Bar, B.'),
):
    out, _ = formatted('@article{k, author={' + author + '}}\\n')
    assert 'author = {' + expected + '}' in out, out
for pages, expected in (('1123-30', '1123--1130'), ('431--57', '431--457'), ('134--1', '134--1'), ('38--3', '38--3'),
                        ('15-1', '15--1'), ('2410--0', '2410--0'), ('12-2', '12--2'), ('583--589', '583--589')):
    assert _common.format_pages(pages) == expected, pages

# R20D-22: a missing comma leaves the entry alone; joined values and '=' inside a value do not count.
broken = '@inproceedings{one,\\n  title={Some learning},\\n  author={Yan, S.}\\n  booktitle={BMVC}\\n}'
for options in ([], ['--sort', 'year'], ['--deduplicate'], ['--rekey']):
    out, errors = formatted(broken + '\\n' + A, *options)
    assert broken in out and 'missing comma before "booktitle"' in errors, out
out, errors = formatted('@article{k, month = 1 # "~" # jan, title={a} # { x = {y}}, note="b = {c}", journal=jgr}\\n')
assert 'Warning' not in errors and '= {a} # { x = {y}}' in out and '= jgr' in out and '{b = {c}}' in out, out

# R20D-25: one DOI on two works drops nothing; the same work under two keys is reported and followed.
B1 = '@incollection{ch1, title={Storage, part I}, doi={10.1/b}}\\n'
out, errors = formatted(B1 + B1.replace('ch1', 'ch2').replace('part I', 'part II'), '--deduplicate')
assert '{ch1,' in out and '{ch2,' in out and 'Shared DOI 10.1/b' in errors, out
child = '@misc{child, crossref={CH2}}\\n'
out, errors = formatted(child + B1 + '% my note\\n' + B1.replace('ch1', 'ch2'), '--deduplicate')
assert '{ch2,' not in out and 'ch2 -> ch1' in errors and 'crossref = {ch1}' in out and '% my note' in out, out
# Biber skips a commented entry: dropping ch2 would lose it.
out, errors = formatted(B1 + '%@misc{ch2, title={Old}}\\n' + B1.replace('ch1', 'ch2'), '--deduplicate')
assert '\\n@incollection{ch2,' in out and '->' not in errors, out
# Only one title in two spellings is one work: a symbol, an accent or another author makes two.
def pair(first, second, author='Doe, Jane'):
    return formatted('@incollection{a, title={' + first + '}, author={Doe, Jane}, doi={10.1/b}}\\n'
                     '@incollection{b, title={' + second + '}, author={' + author + '}, doi={10.1/b}}\\n', '--deduplicate')
for first, second in (('Programming in C', 'Programming in C++'), ('Fe', 'Fe+'), ('Resume', 'Résumé'), ('Uptake of Co', 'Uptake of CO'),
                      ('Energy in {meV}', 'Energy in {MeV}'), ('Output in {mW}', 'Output in {MW}'), ('Energy in meV', 'Energy in MeV'),
                      ('Dose of 5 mg', 'Dose of 5 Mg'), ('{Effects of Polish on Growth}', '{Effects of polish on growth}'),
                      ('Effects of Polish on enamel', 'Effects of polish on enamel'), ('The {Python} Diet', 'the {python} diet'),
                      ('Spin $K$', 'Spin $k$'), ('A_2 phase', 'A2 phase'), ('Na \\\\textsuperscript{+}', 'Na +'), ('α decay', 'β decay')):
    out, errors = pair(first, second)
    assert '{a,' in out and '{b,' in out and 'Shared DOI 10.1/b' in errors and '->' not in errors, out
assert '{b,' in pair('Introduction', 'Introduction', 'Roe, Ray')[0]
for first, second in (('Programming in C++', 'Programming in C++'), ('Caf\u00e9', 'Cafe\u0301'), ('Energy in {meV}', '{Energy in meV}'),
                      ('Deep Learning for DNA Design with Graphs', '{Deep learning for {DNA} design with graphs}.')):
    out, errors = pair(first, second)
    assert '{b,' not in out and 'b -> a' in errors and 'Shared DOI' not in errors, out
# Another given name or another place in the volume makes another work; a shorter form of one name does not.
def works(*fields):
    out, errors = formatted(''.join('@misc{' + key + ', title={Introduction}, doi={10.1/b}, ' + text + '}\\n'
                                    for key, text in zip('abc', fields)), '--deduplicate')
    assert out.count('@misc') == len(fields) or 'Duplicate entry dropped' in errors, errors
    return ''.join(key for key in 'abc' if '{' + key + ',' in out)
jane = 'author={Doe, Jane}'
for second in ('author={Doe, John}', 'author={John Doe}', 'author={Doe, Jr, Jane}', 'author={Doe, Jane and Roe, Ray}', 'year=2020'):
    assert works(jane, second) == 'ab', second
for first, second in (('pages={1--11}', 'pages={13--24}'), ('volume=1', 'volume=2'), ('year=2019', 'year=2020'), ('chapter=1', 'chapter=2'), ('version=1', 'version=2'),
                      ('subtitle={One}', 'subtitle={Two}'), ('editor={Roe, Ray}', 'editor={Poe, Pam}'), ('journal={Nature}', 'journal={Science}'),
                      ('booktitle={Volume {I}}', 'booktitle={Volume {II}}')):
    assert works(jane + ', ' + first, jane + ', ' + second) == 'ab', second
for second in (jane, 'author={Jane Doe}', 'author={Doe, J.}', 'author={Doe J}'):
    assert works(jane + ', pages={1--11}', second + ', pages={1-11}') == 'a', second
assert works('author={Doe, J.}', jane, 'author={Doe, John}') == 'ac'
assert works('author={김, 철}', 'author={김, 철수}') == 'ab'
for first, second in (('year=2009', 'date={2021}'), ('month=jan', 'month={7}'), ('institution={World Bank}', 'institution={Bank of Korea}'),
                      ('maintitle={Algebra}', 'maintitle={Topology}'), ('crossref={k1}', 'crossref={k2}'), ('note={x}', 'crossref={k2}'),
                      ('note={x}', 'ids={old}'), ('journal={Nature}, pages={1--2}', 'journal={Science}, pages={1}')):
    assert works(jane + ', ' + first, jane + ', ' + second) == 'ab', second
for first, second in (('year=2020, month=jan', 'date={2020-01}, month={1}'), ('publisher={Pub}', 'publisher={Pub Inc}, volume=3'),
                      ('journal={J. Phys.}, volume=2, pages={1--2}', 'journaltitle={Journal of Physics}, volume=2, pages={1--2}')):
    assert works(jane + ', ' + first, jane + ', ' + second) == 'a', second
# One key alone does not make one work: the talk and the article of one title stay.
for doi in ('', ', doi={10.1/x}'):
    talk = 's, author={Doe, Jane}, title={Deep Rain}, year=2020' + doi
    out, errors = formatted('@inproceedings{' + talk + ', booktitle={ICML}}\\n@article{' + talk + ', journal={JMLR}}\\n', '--deduplicate')
    assert 'ICML' in out and 'JMLR' in out and 'dropped' not in errors, out
out, errors = formatted('@misc{K, title={T}, doi={10.1/x}}\\n@misc{k, title={T}, doi={10.1/x}}\\n', '--deduplicate')
assert out.count('@misc') == 1 and 'k -> K' in errors, errors  # Biber tells k from K
# A macro is what it stands for where it is used.
for field, one, two in (('title', '"Programming in C"', '"Programming in C" # "++"'), ('author', '"Doe, Jane"', '"Doe, John"'),
                        ('doi', '"10.1/b"', '"10.1/c"')):
    rest = ''.join(', ' + name + '={' + value + '}' for name, value in
                   (('title', 'Programming'), ('author', 'Doe, Jane'), ('doi', '10.1/b')) if name != field)
    text = '@string{topic=' + one + '}\\n@misc{a, ' + field + '=topic' + rest + '}\\n'
    out, errors = formatted(text + '@string{Topic=' + two + '}\\n@misc{b, ' + field + '=topic' + rest + '}\\n', '--deduplicate')
    assert '{a,' in out and '{b,' in out and 'dropped' not in errors, out
    out, errors = formatted(text + '@misc{b, ' + field + '={' + one.strip('"') + '}' + rest + '}\\n', '--deduplicate')
    assert '{b,' not in out and 'b -> a' in errors, out

# R20D-25: a child finds its parent behind it, whichever copy stays. BibTeX itself judges where it is installed.
def printed(text, key):
    folder = r20 / 'bibtex'
    folder.mkdir(exist_ok=True)
    (folder / 'refs.bib').write_text(text, encoding='utf-8')
    (folder / 'refs.aux').write_text('\\\\relax\\n\\\\citation{' + key + '}\\n\\\\bibstyle{plain}\\n\\\\bibdata{refs}\\n', encoding='utf-8')
    code = subprocess.run(['bibtex', 'refs'], cwd=folder, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE).returncode
    return code, ' '.join((folder / 'refs.bbl').read_text(encoding='utf-8').split())
def inherits(text, *options, parents=1):
    out, errors = formatted(text, *options)
    key = out.split('@inproceedings{')[1].split(',')[0]
    paper = next(entry for entry in _common.parse_bibtex(out) if entry['type'] == 'inproceedings')
    parent = format_bibtex._cross_references(paper)[0][1]
    assert out.count('@proceedings{') == parents and out.rindex('@proceedings{' + parent + ',') > out.index('@inproceedings{'), out
    if shutil.which('bibtex'):
        code, reference = printed(text, 'child')
        assert code == 0 and 'Annual Volume' in reference and '2020' in reference, reference
        assert (code, reference.replace('{child}', '{' + key + '}')) == printed(out, key), out
    return out, errors
book = '@proceedings{book, title={Annual Volume}, booktitle={Annual Volume}, year={2020}, publisher={Pub}, doi={10.1/abc}}\\n'
paper = '@inproceedings{child, title={A Paper}, author={Smith, John}, crossref={book}}\\n'
other = book.replace('{book,', '{volume,')
undated = book.replace(', doi={10.1/abc}', '')
named = '@string{p = "Pub"}\\n' + book.replace('{Pub}', 'p')
for options in (['--deduplicate'], ['--rekey', '--deduplicate'], ['--rekey', '--deduplicate', '--sort', 'year']):
    out, errors = inherits(book + '% my note\\n' + paper + book, *options)
    assert 'Duplicate entry dropped' in errors and '% my note' in out, errors
    inherits(other + paper + '@comment{c}\\n' + book, *options)
    inherits(undated + paper + undated, *options)
    inherits(book + undated.replace('Annual Volume}, b', 'Another Volume}, b') + paper + book, *options, parents=2)
    # The copy that the child inherits from differs, or its macro does: both stay at their place.
    inherits(book.replace('Pub', 'Press') + paper + book, *options, parents=2)
    inherits(paper + other.replace('Pub', 'Press') + book, *options, parents=2)
    inherits(named + paper + named.replace('"Pub"', '"Publisher"'), *options, parents=2)
inherits(book + paper + book, '--rekey', parents=2)
assert 'not sorted' in inherits(book + paper + book, '--sort', 'year', parents=2)[1]  # both behind the child is a BibTeX error

# R20D-25: a parent named through a macro or a joined value is followed too; other uses of the macro stay.
def cited(text, key):
    folder = r20 / 'biber'
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir()
    (folder / 'refs.bib').write_text(text, encoding='utf-8')
    (folder / 'test.tex').write_text('\\\\documentclass{article}\\\\usepackage[backend=biber,minxrefs=1]{biblatex}\\\\addbibresource{refs.bib}'
                                     '\\\\begin{document}\\\\cite{' + key + '}\\\\printbibliography\\\\end{document}', encoding='utf-8')
    subprocess.run(['pdflatex', '-interaction=nonstopmode', 'test.tex'], cwd=folder, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE)
    if (folder / 'test.bcf').is_file():
        assert subprocess.run(['biber', 'test'], cwd=folder, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE).returncode == 0
        return [part.split('}')[0] for part in (folder / 'test.bbl').read_text(encoding='utf-8').split('\\\\entry{')[1:]]
macro = '@string{parentname = "book"}\\n@misc{note, title=parentname}\\n'
for value in ('parentname', '"bo" # "ok"', 'undefined # {book}'):
    joined = paper.replace('{book}', value)
    for options in (['--deduplicate'], ['--rekey', '--deduplicate'], ['--rekey', '--deduplicate', '--sort', 'year'], ['--rekey']):
        out, errors = inherits(macro + joined + book, *options)
        assert '= parentname\\n' in out and '@string{parentname = "book"}' in out, out
        out, errors = inherits(macro + book + joined + book, *options, parents=1 if '--deduplicate' in options else 2)
    xref = macro + joined.replace('crossref', 'xref') + book
    out, errors = formatted(xref, '--rekey', '--deduplicate')
    _, child, parent = _common.parse_bibtex(out)
    keys = [child['key'], parent['key']]
    assert child['fields']['xref'] == keys[1] != 'book', out
    if value == 'parentname' and shutil.which('biber') and shutil.which('pdflatex'):
        before = cited(xref, 'child')
        assert before is None or (sorted(before), sorted(cited(out, keys[0]))) == (['book', 'child'], sorted(keys)), out
# BibTeX and Biber read these differently: keys, copies and order stay.
for text in ('@comment{@string{parentname = "book"}}\\n' + book + paper.replace('{book}', 'parentname') + book,
             '% @string{parentname = "book"}\\n' + paper.replace('{book}', 'parentname') + book,
             paper + '@comment{' + book.strip() + '}\\n' + book):
    out, errors = formatted(text, '--rekey', '--deduplicate', '--sort', 'year')
    assert 'read this cross-reference differently' in errors and '{child,' in out and out.count('{book,') == text.count('{book,'), out
# Keys that a comment, an xdata field or a set uses stay; BibTeX reads entries inside comments.
old = '@comment{@misc{Doe2020deep, title={Old}, crossref={par}}}\\n'
par = '@book{par, title={Par}, doi={10.1/p}}\\n'
out, _ = formatted(old + '@misc{x, author={Doe, Jane}, title={Deep}, year=2020}\\n' + par.replace('{par,', '{first,') + par, '--rekey', '--deduplicate')
assert '@misc{Doe2020deepb,' in out and '@book{par,' in out, out
for field in ('xdata={par}', 'related={x, par}', 'entryset = "par,x"'):
    out, _ = formatted('@misc{x, title={X}, ' + field + '}\\n' + par.replace('{par,', '{first,') + par, '--rekey', '--deduplicate')
    assert '@book{par,' in out, out
# R21D-06: so do keys that Biber finds through a macro, a joined value or one field, and those of @xdata and @set.
author = 'author={Roe, Ray}, title={Other work}, year={2001}'
for text in ('@string{Shared = {pa}}\\n@misc{x, xdata = shared # "r"}', '@string{two = {x, par}}\\n@misc{x, RELATED = two}',
             '@string{a = "pa"}\\n@string{a = a # "r"}\\n@set{x, entryset = "y," # a}', '@misc{x, publisher={xdata=par-publisher}}',
             '@misc{x, author={Doe, Jane and xdata=par-author-2}}', '@string{ref = "XDATA=par"}\\n@misc{x, location = {London and } # ref # "-location-1"}'):
    out, _ = formatted(text + '\\n@book{par, ' + author + '}\\n', '--rekey')
    assert '@book{par,' in out and all(line in out for line in text.splitlines() if '@string' in line), out
out, _ = formatted('@misc{x, author={xdata=my-par-2-author-1}}\\n' + ''.join('@book{' + key + ', ' + author + '}\\n' for key in ('my', 'my-par', 'my-par-2', 'other')), '--rekey')
assert [entry['key'] for entry in _common.parse_bibtex(out)][1:] == ['my', 'my-par', 'my-par-2', 'Roe2001other'], out
out, _ = formatted('@xdata{common, ' + author + '}\\n@set{both, entryset={x}, ' + author + '}\\n@misc{x, ' + author + '}\\n', '--rekey', '--deduplicate')
assert '@xdata{common,' in out and '@set{both,' in out and '{x,' in out, out
# A later definition is not the one that the entry uses; an undefined macro is empty; one that only BibTeX reads settles nothing.
out, _ = formatted('@string{p = "one"}\\n@misc{x, xdata=p, related=jan}\\n@string{p = "two"}\\n@book{one, ' + author + '}\\n@book{two, ' + author + '}\\n', '--rekey')
assert '@book{one,' in out and '@book{two,' not in out, out
out, errors = formatted('@string{p = "one"}\\n@comment{@string{p = "two"}}\\n@misc{x, xdata=p}\\n@book{one, ' + author + '}\\n', '--rekey')
assert '@book{one,' in out and 'differently' in errors, out
# Every @string in a comment counts, a decomposed key is a key, Biber reads the last value of a repeated field.
out, errors = formatted('@string{p = "New"}\\n@misc{b, note=p}\\n@comment{@string{o = "x"}\\n@string{p = "Old"}}\\n@misc{a, note=p}\\n', '--sort', 'key')
assert 'not sorted' in errors, errors
for options in (['--sort', 'title'], ['--rekey'], ['--rekey', '--deduplicate', '--sort', 'title']):
    inherits(paper.replace('{book}', '{E\u0301cole}') + book.replace('{book,', '{E\u0301cole,'), *options)
out, _ = formatted('@misc{k, crossref={p1}, crossref={p2}, crossref={p1}}\\n')
assert [part[:2] for part in out.split('{p')[1:]] == ['1}', '2}', '1}'], out
# Entries that name each other through xref have no order in which the parent is sure to come last.
cycle = paper.replace('crossref', 'xref={b}, crossref') + '@misc{b, title={S}, xref={child}}\\n' + book
inherits(cycle.replace('book}', 'zz}').replace('{book,', '{zz,'), '--sort', 'key', '--descending')
# BibTeX takes p1 and P1 for one key, Biber for two: the parent stays the one BibTeX finds, neither is renamed or merged.
def years(*items):
    return ''.join(paper.replace('{book}', '{P1}') if item == 'child' else
                   book.replace('{book,', '{' + item[0] + ',').replace('2020', item[1]) for item in items)
for text, kept in ((years('child', ('P1', '2020'), ('p1', '2019')), False), (years(('p1', '2019'), 'child', ('P1', '2020')), True),
                   (years('child', ('P1', '2020'), ('p1', '2020')), False)):
    for options in (['--sort', 'year'], ['--rekey', '--deduplicate', '--sort', 'year'], ['--deduplicate']):
        out, errors = formatted(text, *options)
        assert out.index('{P1,') > out.index('@inproceedings{') and '{p1,' in out and 'crossref = {P1}' in out, out
        assert (out.index('{p1,') < out.index('@inproceedings{')) == kept and (not kept or 'not sorted' in errors or '--sort' not in options), out
        if shutil.which('bibtex'):
            assert '2020' in printed(text, 'child')[1] and '2020' in printed(out, out.split('@inproceedings{')[1].split(',')[0])[1], out
# --rekey makes no two keys that differ only in case.
out, errors = formatted('@misc{a, title={Deep}, author={LeBlanc, A}}\\n@misc{b, title={Deep}, author={Leblanc, B}}\\n', '--rekey')
assert len({entry['key'].lower() for entry in _common.parse_bibtex(out)}) == 2, out
# A macro that is defined behind its use, like a month of the style, keeps its place.
out, errors = formatted('@misc{b, title={B}, month=jan}\\n@string{jan = "January"}\\n@misc{a, title={A}, month=jan}\\n', '--sort', 'key')
assert 'not sorted' in errors and out.index('{b,') < out.index('@string') < out.index('{a,'), out
out, errors = formatted(B1 + B1, '--deduplicate')
assert out.count('@incollection') == 1 and '->' not in errors, out

# R21D-04: a script that adds entries leaves out a work that is there and gives another one a key of its own.
def record(title, author='Smith, Jane', doi='', year='2020', **more):
    return dict(title=title, authors=author, doi=doi, year=year, journal='J', venue='J', type='article', entry_type='article', **more)
found = []
class Offline:
    def __init__(self, *_, **__): pass
    def search(self, *_, **__): return found
    def fetch_metadata(self, records): return records
    def doi_to_bibtex(self, doi): return next(ext.metadata_to_bibtex(r) for r in found if r['doi'] == doi)
    def convert_multiple(self, dois, delay): return [self.doi_to_bibtex(doi) for doi in dois]
    def extract_record(self, title): return next(dict(r, bibtex=ext.metadata_to_bibtex(r)) for r in found if r['title'] == title)
for module, name in ((search_pubmed, 'PubMedSearcher'), (search_openalex, 'OpenAlexSearcher'), (search_google_scholar, 'GoogleScholarSearcher'),
                     (doi_to_bibtex, 'DOIConverter'), (extract_metadata, 'MetadataExtractor')):
    offline = type(name, (Offline,), {'metadata_to_bibtex': lambda self, r, render=getattr(module, name): getattr(render, 'metadata_to_bibtex')(self, r)})
    setattr(module, name, offline)
search_google_scholar.SCHOLARLY_AVAILABLE = True
extract_metadata.time = types.SimpleNamespace(sleep=lambda _: None)
def add(module, *records, output=bib20):
    found[:] = records
    query = {doi_to_bibtex: [r['doi'] for r in records], extract_metadata: [part for r in records for part in ('--doi', r['title'])]}
    code, out, errors = run(module, *query.get(module, ['q']), '--format', 'bibtex', *(['--output', output, '--append'] if output else []))
    assert code == 0, errors
    text = bib20.read_text(encoding='utf-8') if output else out
    return [entry['key'] for entry in _common.parse_bibtex(text)], errors
graphs, trees = record('Learning graphs', doi='10.1/graphs', pages='1-5'), record('Learning trees', 'Smith, John', '10.1/trees')
for module, _ in commands:
    bib20.unlink(missing_ok=True)
    assert add(module, graphs, trees, graphs)[0] == ['Smith2020learning', 'Smith2020learninga'], module
    before = bib20.read_bytes(), bib20.stat().st_mtime_ns
    keys, errors = add(module, trees, graphs)
    assert before == (bib20.read_bytes(), bib20.stat().st_mtime_ns) and errors.index('Cite Smith2020learninga (already') < errors.index('Cite Smith2020learning (already'), errors
    assert 'rote 0 ' in errors, errors
    keys, errors = add(module, record('Learning rivers', 'Smith, Jo', '10.1/rivers'))
    assert keys[2:] == ['Smith2020learningb'] and 'Cite Smith2020learningb (Smith2020learning is taken)' in errors and bib20.read_bytes().startswith(before[0]), errors
    assert add(module, graphs, trees, graphs, output=None)[0] == ['Smith2020learning', 'Smith2020learninga'], module
def appended(text, new, module=doi_to_bibtex):
    bib20.write_bytes(text.encode('utf-8'))
    keys, errors = add(module, new)
    assert bib20.read_bytes().startswith(text.encode('utf-8')), text
    return keys, errors
# The same DOI in any spelling, also through a macro, with the same title is the same work, however databases word the rest.
for doi in ('{https://doi.org/10.1/GRAPHS}', '"DOI: 10.1/graphs"', 'pre # "/graphs"', '{{10.1/graphs}}', '{10.1/graphs.}', '{www.doi.org/10.1/graphs}', '{doi.org/10.1%2Fgraphs}'):
    for rest in ('title={Learning Graphs}', 'title={{Learning graphs}}, author={Smith, J.}, year=2019, note={read}, ids={old}', 'title={Learning graphs}, author={Roe, Ray}, pages={7}',
                 'author={Smith, J.}, note={read}', 'keywords={read}'):
        keys, errors = appended('@string{Pre = "10.1"}\\r\\n@misc{mine, doi=' + doi + ', ' + rest + '}\\r\\n', graphs)
        assert keys == ['mine'] and 'Cite mine (already there' in errors, errors
for entry in ('@article{mine, title={Learning graphs, part II}', '@article{mine, title={Learning graphs}, subtitle={Part II}', '@article{mine, title={Learning graphs}, chapter=2',
              '@article{mine, author={Roe, Ray}', '@xdata{mine, title={Learning graphs}', '@set{mine, entryset={x}, title={Learning graphs}'):
    keys, errors = appended(entry + ', doi={10.1/graphs}}\\n', graphs)
    assert keys == ['mine', 'Smith2020learning'] and 'Shared DOI 10.1/graphs: Smith2020learning added beside mine' in errors, errors
for doi in (r'10.1/a\\_b', r'10.1/a{\\_}b', 'https://doi.org/10.1/a%5fb'):
    assert appended('@misc{mine, title={Learning graphs}, doi={' + doi + '}}\\n', record('Learning graphs', doi='10.1/a_b'))[0] == ['mine'], doi
for old, new in ((r'Fl{\\"u}sse, Ma{\\ss} und S{\\o}ren: {\\it E.~coli} {\\textendash} CO\\textsubscript{2}--fixation', 'Flüsse, Maß und Søren: <i>E. coli</i> – CO<sub>2</sub>-Fixation'),
                 (r'Learning graphs}, subtitle={A review', 'Learning graphs: a review')):
    assert appended('@article{mine, doi={10.1/graphs}, title={' + old + '}}\\n', record(new, doi='10.1/graphs'))[0] == ['mine'], old
assert len(appended(r'@article{mine, doi={10.1/graphs}, title={The $\\alpha$ decay}}', record(r'The $\\beta$ decay', doi='10.1/graphs'))[0]) == 2
# An entry whose key cites another one, for BibTeX or Biber, is not named: the work gets a key that cites it.
again = '@article{Smith2020learning, title={Learning graphs}, doi={10.1/graphs}}\\n'
for text in ('@article{smith2020LEARNING, title={Learning trees}, doi={10.1/trees}}\\n' + again, '@misc{x, ids={Smith2020learning}, title={Learning trees}}\\n' + again,
             '%@misc{Smith2020learning, title={Learning trees}}\\n' + again, '@comment{@misc{Smith2020learning, title={Learning trees}}}\\n' + again):
    keys, errors = appended(text, graphs)
    assert keys[-1] == 'Smith2020learninga' and 'Cite Smith2020learninga (Smith2020learning is taken)' in errors and 'Shared DOI' in errors, errors
    text = bib20.read_bytes()
    assert 'Cite Smith2020learninga (already' in add(doi_to_bibtex, graphs)[1] and bib20.read_bytes() == text, text
# An old copy in a comment behind the entry hides nothing.
assert appended(again + '@comment{the preprint: @misc{Smith2020learning, title={Learning graphs}, year=2019}}\\n', graphs)[0] == ['Smith2020learning']
# A key is taken in any case, as an alias, and where only BibTeX or only the author can read its entry.
other = 'title={Another}, author={Roe, Ray}, year=2020'
for text in ('@misc{smith2020LEARNING, ' + other + '}\\n', '@misc{x, ids={y, Smith2020learning}, ' + other + '}\\n', '@comment{@misc{Smith2020learning, ' + other + '}}\\n',
             '%@misc{Smith2020learning, title={Learning graphs}, doi={10.1/graphs}}\\n', '@misc{Smith2020learning, title={Learning graphs} doi={10.1/graphs}}\\n'):
    keys, errors = appended(text, graphs)
    assert keys[-1] == 'Smith2020learninga' and 'Cite Smith2020learninga' in errors, text
assert appended('@string{Smith2020learning = "x"}\\n@preamble{"Smith2020learning"}\\n', graphs)[0] == ['Smith2020learning']
# Without a DOI, one search added twice is there already; the same title in another journal or type is another work.
plain = record('Learning graphs')
copy = 'title={Learning graphs}, author={Smith, Jane}, year=2020'
assert appended('@article{Smith2020learning, ' + copy + ', journal={J}, keywords={read}}\\n', plain, search_google_scholar)[0] == ['Smith2020learning']
for text in ('@inproceedings{Smith2020learning, ' + copy + ', booktitle={J}}\\n', '@article{Smith2020learning, ' + copy + ', journaltitle={K}}\\n',
             '@article{Smith2020learning, title={Learning graphs}, author={Smith, Jane}, journal={J}}\\n', '@article{Smith2020learning, ' + copy + ', journal={J}, doi={10.1/graphs}}\\n'):
    assert appended(text, plain, search_google_scholar)[0] == ['Smith2020learning', 'Smith2020learninga'], text
# The copy may have another key, from the author or from --rekey.
for key in ('mine', 'Smith2020learningb'):
    assert appended('@article{' + key + ', ' + copy + ', journal={J}}\\n', plain, search_google_scholar)[0] == [key], key
# Records with one title and year are other works when only their identifier differs, and a second search adds none of them.
for module, one, two in ((search_openalex, dict(openalex_id='https://openalex.org/W1'), dict(openalex_id='https://openalex.org/W2')), (search_pubmed, dict(pmid='1'), dict(pmid='2')),
                         (search_google_scholar, dict(url='https://a.org/1'), dict(url='https://a.org/2')), (extract_metadata, dict(isbn='1'), dict(isbn='2')), (search_openalex, {}, dict(openalex_id='https://openalex.org/W2'))):
    records = [dict(record('Data Management Plan', ''), **more) for more in (one, two)]
    if module is extract_metadata:
        records = [_common.render_entry('book', 'unknown2020data', dict(title='Data Management Plan', year='2020', **more)) for more in (one, two)]
        assert len(_common.new_entries(records + records)) == 2, more
        continue
    bib20.unlink()
    for _ in range(2):
        assert add(module, *records)[0] == ['unknown2020data', 'unknown2020dataa'], module

# R19M-50 & R19M-51: case-insensitive !TeX root, only pick roots that include target, replace non-UTF8.
sys.path.insert(0, str(skills / 'latex-compile/scripts'))
import compile_latex
r51 = work / 'r51'
(r51 / 'chapters').mkdir(parents=True)
(r51 / 'cover.tex').write_text(r'\\documentclass{article}\\begin{document}Hi\\end{document}', encoding='utf-8')
(r51 / 'main.tex').write_text(r'\\documentclass{article}\\begin{document}\\input{intro}\\input{chapters/one}\\end{document}', encoding='utf-8')
(r51 / 'intro.tex').write_text('Intro', encoding='utf-8')
(r51 / 'chapters/one.tex').write_text('% !TeX root = ../main.tex\\nOne', encoding='utf-8')
assert compile_latex.resolve_tex_root(r51 / 'chapters/one.tex') == (r51 / 'main.tex').resolve()
assert compile_latex.resolve_tex_root(r51 / 'intro.tex') == (r51 / 'main.tex').resolve()
attempt = compile_latex.run_compile_attempt(
    command=[sys.executable, '-c', 'import sys; sys.stdout.buffer.write(b"overfull " + bytes([0xe9]))'],
    compiler='texlive', cwd=r51, env=dict(os.environ), pdf_path=r51 / 'main.pdf',
)
assert attempt['exitCode'] == 0 and 'overfull' in attempt['log']

# R19M-53: expand bin/* glob for custom --target-root.
sys.path.insert(0, str(skills / 'texlive-runtime-installer/scripts'))
import install_texlive
r53 = work / 'r53_tl'
(r53 / 'bin' / 'x86_64-linux').mkdir(parents=True)
captured = []
orig_run, orig_detect = install_texlive.run_install, install_texlive.detect_texlive
try:
    install_texlive.run_install = lambda **_: None
    def _fake_detect(extra=None):
        captured.append(extra)
        return {'status': 'existing-usable' if extra else 'missing', 'reason': 'ok', 'activeBinDir': extra[0] if extra else None}
    install_texlive.detect_texlive = _fake_detect
    orig_argv = sys.argv
    sys.argv = ['install_texlive.py', '--install-managed-full', '--force-managed', '--target-root', str(r53)]
    assert install_texlive.main() == 0
    sys.argv = orig_argv
finally:
    install_texlive.run_install, install_texlive.detect_texlive = orig_run, orig_detect
assert captured[-1] == [os.fspath((r53 / 'bin' / 'x86_64-linux').resolve())], captured

# R19M-58: scientific-writing Unicode titles, stripped evidence markers, whole-word placeholder.
sys.modules.pop('_common', None)
sys.path.insert(0, str(skills / 'scientific-writing/scripts'))
import check_references, audit_claims, lint_manuscript
assert check_references.normalize_title('AI 기반 구조 예측') != check_references.normalize_title('AI 윤리와 책임')
ac_issues, _ = audit_claims.audit_markdown('Earlier work describes the method. [@E001]\\n', {}, {'E001': True})
assert not any(i.code == 'UNTAGGED_NUMERIC_CONTENT' for i in ac_issues)
assert not any(i.code == 'UNRESOLVED_PLACEHOLDER' for i in lint_manuscript.lint_text('See [Additional file 1](extra.pdf).\\n', None))
assert any(i.code == 'UNRESOLVED_PLACEHOLDER' for i in lint_manuscript.lint_text('See [add citation].\\n', None))
`;
    // A file, as Windows takes no command line of more than 32,767 characters.
    await writeFile(join(work, 'check.py'), pyScript);
    execFileSync(python, ['-B', join(work, 'check.py'), join(root, 'skills'), work], {
      stdio: 'pipe',
      env: { ...process.env, PYTHONUTF8: '1', PYTHONIOENCODING: 'utf-8' },
    });
  }
} finally { await rm(work, { recursive: true, force: true }); }
console.log('PASS eight bundled skills, complete Pi/Humanizer/T3 MIT notices, Claude Agent SDK notice, source provenance, verified DOI fallback and read-only preflight');
