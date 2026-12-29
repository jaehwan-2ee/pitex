#!/usr/bin/env node
// Contract check for the Markdown preview renderer: rebuilds
// Mac/Resources/markdown-preview.html in --check mode, loads the vendor libs
// + preview.js in a vm context, and asserts on rendered samples and the CSP.
import { readFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const VENDOR = join(ROOT, 'Assets', 'markdown-preview', 'vendor');
const OUT = join(ROOT, 'Mac', 'Resources', 'markdown-preview.html');

let failures = 0;
function check(name, ok) {
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}`);
  if (!ok) failures++;
}

execFileSync(process.execPath, [join(ROOT, 'Tools', 'build-markdown-preview.mjs'), '--check'],
  { stdio: 'inherit' });

const ctx = vm.createContext({
  // markdown-it's punycode table is base64; browsers provide these, vm doesn't.
  atob: s => Buffer.from(s, 'base64').toString('binary'),
  btoa: s => Buffer.from(s, 'binary').toString('base64'),
});
for (const src of [
  'markdown-it/markdown-it.min.js',
  'katex/katex.min.js',
  'markdown-it-texmath/texmath.js',
  join('..', 'preview.js'),
])
  vm.runInContext(await readFile(join(VENDOR, src), 'utf8'), ctx, { filename: src });

const render = vm.runInContext('renderMarkdown', ctx);
check('renderMarkdown exposed', typeof render === 'function');

const html = render([
  '# Heading',
  '',
  'para with ~~strike~~ and $a^2$ inline',
  '',
  '- item one',
  '- item two',
  '',
  '| a | b |',
  '|---|---|',
  '| 1 | 2 |',
  '',
  '$$\\int_0^1 x\\,dx$$',
  '',
  '```math',
  'x + y',
  '```',
  '',
  '\\[x\\]',
  '',
  'inline \\(y\\) here',
  '',
  '$\\frac{$',
  '',
  '<details><summary>x</summary>y</details>',
  '',
  '<script>alert(1)</script>',
  '',
  '[bad](javascript:alert(1)) [good](https://example.com)',
  '',
  '![img](pics/rel.png)',
  '',
  '> quoted',
  '',
  '---',
].join('\n'));

check('heading renders', /<h1[^>]*>Heading<\/h1>/.test(html));
check('list renders', /<li[^>]*>item one<\/li>/.test(html));
check('GFM table renders', html.includes('<table') && html.includes('<td>1</td>'));
check('~~strike~~ renders', html.includes('<s>strike</s>'));
check('inline $a^2$ renders katex', html.includes('class="katex"'));
check('$$ display math renders', html.includes('katex-display'));
check('```math fence renders display math', render('```math\nx+y\n```').includes('katex-display'));
check('\\[x\\] renders display math', render('\\[x\\]').includes('katex-display'));
check('\\(y\\) renders inline math', render('\\(y\\)').includes('class="katex"'));
check('bad formula keeps katex error span', html.includes('katex-error'));
check('raw HTML passes through', html.includes('<details><summary>x</summary>y</details>'));
check('data-line on heading', /<h1 data-line="0">/.test(html));
check('data-line on paragraph', /<p data-line="2">/.test(html));
check('data-line on list item', /<li data-line="4">/.test(html));
check('data-line on table', /<table data-line="7">/.test(html));
check('data-line on display math', /<section data-line="11">/.test(html));
check('data-line on math fence', /<section data-line="13">/.test(html));
check('data-line on html block', /<div data-line="23">/.test(html));
check('data-line on blockquote', /<blockquote data-line="31">/.test(html));
check('data-line on hr', /<hr data-line="33">/.test(html));
check('javascript: link gets no href', !html.includes('href="javascript:'));
check('https link kept', html.includes('href="https://example.com"'));
check('relative image src kept', html.includes('src="pics/rel.png"'));

// Math that wraps across the lines of one paragraph (a reported document).
const count = (s, re) => (s.match(re) || []).length;
const wrapped = render([
  'Text right before display math.',
  '\\[',
  '\\rho_N=\\widehat R_N',
  '-\\inf_{\\phi}\\widehat R_N\\ge0',
  '\\]',
  'then \\(R\\le G_N',
  '\\le\\inf R\\) and $a',
  '+b$ end.',
].join('\n'));
check('\\[…\\] inside a paragraph renders as display math', count(wrapped, /class="katex-display"/g) === 1);
check('\\(…\\) and $…$ across a line break render', count(wrapped, /class="katex"/g) === 3);
check('prices across lines stay text', count(render('costs $5 and\nthen $10 total'), /class="katex"/g) === 0);
// An escaped delimiter inside wrapped math does not close it.
const whole = (text, tex) => {
  const out = render(text);
  return count(out, /class="katex"/g) === 1 && !out.includes('katex-error') &&
    out.includes(`<annotation encoding="application/x-tex">${tex}</annotation>`);
};
check('wrapped $…$ runs past an escaped dollar',
  whole('$a +\n\\text{\\$5}$ end', 'a +\n\\text{\\$5}'));
check('wrapped \\[…\\] runs past a \\\\ before a bracket',
  whole('so \\[\\begin{matrix}[a\n\\\\]\\end{matrix}\\] end', '\\begin{matrix}[a\n\\\\]\\end{matrix}'));
// R17L-12: the same holds where texmath's own rules see the math first.
check('\\[…\\] at the start of a block runs past a \\\\ before a bracket',
  whole('\\[\\begin{matrix}[a\n\\\\]\\end{matrix}\\]', '\\begin{matrix}[a\n\\\\]\\end{matrix}'));
for (const [where, before, after] of [['at the start of a block', '', ''], ['inside a paragraph', 'so ', ' end']])
  check(`\\(…\\) ${where} runs past a \\\\ before a parenthesis`,
    whole(`${before}\\(\\begin{matrix}a\\\\)b\\end{matrix}\\)${after}`, '\\begin{matrix}a\\\\)b\\end{matrix}'));
check('a numbered \\[…\\] runs past a \\\\ before a bracket',
  whole('\\[a\\\\]b\\] (1)', 'a\\\\]b') && render('\\[a\\\\]b\\] (1)').includes('<span>(1)</span>'));
// R17L-13: text after a display on its last line stays, and so does a second display.
// `<x>` stands for the display x, the rest is what the reader sees.
const katexDisplay = vm.runInContext('tex => katex.renderToString(tex, { displayMode: true, throwOnError: false })', ctx);
const reads = text => ['x', 'y'].reduce((out, tex) => out.replaceAll(katexDisplay(tex), `&lt;${tex}&gt;`), render(text))
  .replace(/<[^>]*>/g, '').replaceAll('&lt;', '<').replaceAll('&gt;', '>').trim();
for (const [open, close] of [['\\[', '\\]'], ['$$', '$$']]) {
  const x = `${open}x${close}`, y = `${open}y${close}`;
  check(`${x} keeps the text after it`, reads(`${x} tail here`) === '<x> tail here');
  check(`${x} (1) keeps its number`, reads(`${x} (1)`) === '<x>(1)' && render(`${x} (1)`).includes('class="eqno"'));
  check(`${x} takes a number after spaces and tabs`, reads(`${x} \t(1)`) === '<x>(1)');
  // R18L-21: a paragraph or line in parentheses below a display is not its number.
  for (const gap of ['\n', '\n\n', '\r\n\r\n', ' \n \n'])
    check(`${x} takes no number across ${JSON.stringify(gap)}`,
      !render(`${x}${gap}(a)`).includes('class="eqno"') && reads(`${x}${gap}(a)`) === '<x>(a)');
  check(`${x} leaves the Markdown of a paragraph in parentheses`, render(`${x}\n\n(by **Lemma 2**)`).includes('<p data-line="2">(by <strong>Lemma 2</strong>)</p>'));
  check(`${x} (1) keeps the text after it`, reads(`${x} (1) tail here`) === '<x> (1) tail here');
  check(`${x} and ${y} on one line both render`, reads(`${x} and ${y}`) === '<x> and <y>');
  check(`${x} and ${y} on one line keep the text after them`, reads(`${x} and ${y} tail here`) === '<x> and <y> tail here');
  check(`${x} with text does not merge with ${y} on the next line`, reads(`${x} tail here\n${y}`) === '<x> tail here\n<y>');
  check(`${x} with spaces after it stays a block`, render(`${x} \t`).startsWith('<section data-line="0">'));
}
check('an even number of backslashes leaves the dollar closing',
  whole('$a\nb\\\\$ end', 'a\nb\\\\'));
check('wrapped price with an escaped dollar stays text',
  count(render('costs $5 and\n\\$6 then $10 total $ x'), /class="katex"/g) === 0);
// R19M-43: `$$` display math containing `\$` or nested `\text{$x$}`.
check('$$ display math keeps escaped dollar',
  whole('$$\nC = \\$5\n$$', '\nC = \\$5\n'));
check('$$ display math keeps nested \\text{$x$}',
  whole('$$f(x) = 0 \\text{ if $x$ is odd}$$', 'f(x) = 0 \\text{ if $x$ is odd}'));
check('inline $$ display math keeps escaped dollar',
  whole('before $$C = \\$5$$ after', 'C = \\$5'));
// R19L-42: price before inline formula on the same line stays text.
check('price before $n$ on one line renders only $n$',
  whole('It costs $5 for $n$ items.', 'n') && render('It costs $5 for $n$ items.').includes('$5 for '));
check('price before $n$ without space stays text when followed by digit',
  count(render('costs $5/$10 total'), /class="katex"/g) === 0);

const page = await readFile(OUT, 'utf8');
const csp = page.match(/<meta http-equiv="Content-Security-Policy"\s+content="([^"]+)"/);
check('CSP meta present', !!csp);
const scriptSrc = csp?.[1].match(/script-src ([^;]+)/)?.[1] ?? '';
check('script-src uses a sha256 hash', /^'sha256-[A-Za-z0-9+/=]+'$/.test(scriptSrc));
check('script-src has no unsafe-inline', !scriptSrc.includes('unsafe-inline'));
// Browsers hash the script after the HTML parser folds CRLF/CR into LF, so a
// single CR makes the CSP hash miss and the whole preview stays blank.
check('page has no CR characters', !page.includes('\r'));
check('no CSP-blocked font fallbacks', !page.includes('url(fonts/'));

const bundle = page.match(/<script>([\s\S]*)<\/script>/)?.[1] ?? '';
const hash = createHash('sha256').update(bundle).digest('base64');
check('CSP hash matches the inline script bundle', scriptSrc === `'sha256-${hash}'`);
// Raw <script> may appear in the rendered HTML — the CSP is what blocks it.
check('raw script tag passes through (CSP blocks it)', html.includes('<script>alert(1)</script>'));
check('raw script tag absent from page bundle', !bundle.includes('<script>alert(1)'));

if (failures) {
  console.error(`${failures} check(s) failed`);
  process.exit(1);
}
console.log('markdown preview checks passed');
