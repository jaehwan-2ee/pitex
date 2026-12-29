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
import io, json, os, sys, tempfile, types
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
assert '{First}' in out46 and '{Second}' not in out46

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
    execFileSync(python, ['-B', '-c', pyScript, join(root, 'skills'), work], {
      stdio: 'pipe',
      env: { ...process.env, PYTHONUTF8: '1', PYTHONIOENCODING: 'utf-8' },
    });
  }
} finally { await rm(work, { recursive: true, force: true }); }
console.log('PASS eight bundled skills, complete Pi/Humanizer/T3 MIT notices, Claude Agent SDK notice, source provenance, verified DOI fallback and read-only preflight');
