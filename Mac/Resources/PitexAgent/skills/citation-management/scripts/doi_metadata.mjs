#!/usr/bin/env node
// Pitex-authored DOI metadata helper. No project mutation or dependencies.
import { pathToFileURL } from 'node:url';

export function normalizeDOI(value) {
  const doi = value.trim().replace(/^doi:\s*/i, '').replace(/^https?:\/\/(?:dx\.)?doi\.org\//i, '');
  if (!/^10\.\d{4,9}\/\S+$/i.test(doi)) throw new Error('Provide a DOI or doi.org URL.');
  return doi.toLowerCase();
}

async function request(url, accept) {
  const response = await fetch(url, {
    headers: { Accept: accept, 'User-Agent': 'Pitex citation-management/1.0' },
    signal: AbortSignal.timeout(15000),
  });
  if (!response.ok) throw new Error(`Metadata service returned HTTP ${response.status}.`);
  const text = await response.text();
  if (text.length > 2_000_000) throw new Error('Metadata response is too large.');
  return JSON.parse(text);
}

export async function lookupDOI(value, load = request) {
  const doi = normalizeDOI(value);
  let metadata;
  try {
    metadata = await load(`https://doi.org/${encodeURIComponent(doi)}`, 'application/vnd.citationstyles.csl+json');
    if (normalizeDOI(metadata.DOI ?? '') !== doi) throw new Error('The returned DOI does not match.');
  } catch {
    const result = await load(`https://api.crossref.org/works/${encodeURIComponent(doi)}`, 'application/json');
    metadata = result.message;
    if (!metadata || normalizeDOI(metadata.DOI ?? '') !== doi) throw new Error('No matching DOI metadata was returned.');
  }
  return metadata;
}

const HTML_ENTITIES = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ', ndash: '--', mdash: '---' };
const HTML_TAG_COMMANDS = { i: '\\emph', em: '\\emph', italic: '\\emph', b: '\\textbf', strong: '\\textbf', bold: '\\textbf', sup: '\\textsuperscript', sub: '\\textsubscript', scp: '\\textsc', sc: '\\textsc' };

function decodeEntities(value) {
  return String(value ?? '').replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (full, body) => {
    if (body.startsWith('#x') || body.startsWith('#X')) return String.fromCodePoint(parseInt(body.slice(2), 16));
    if (body.startsWith('#')) return String.fromCodePoint(parseInt(body.slice(1), 10));
    return HTML_ENTITIES[body.toLowerCase()] ?? full;
  });
}

function escapePlainTex(value) {
  return decodeEntities(value).replace(/[\\{}%&#_$]/g, c => ({ '\\': '\\textbackslash{}', '{': '\\{', '}': '\\}', '%': '\\%', '&': '\\&', '#': '\\#', '_': '\\_', '$': '\\$' })[c]);
}

function tex(value) {
  const input = String(value ?? '');
  const tagPattern = /<(?:jats:)?(i|em|italic|b|strong|bold|sup|sub|scp|sc)\b[^>]*>([\s\S]*?)<\/(?:jats:)?\1>/gi;
  let out = '';
  let last = 0;
  for (const match of input.matchAll(tagPattern)) {
    if (match.index > last) out += escapePlainTex(input.slice(last, match.index));
    const cmd = HTML_TAG_COMMANDS[match[1].toLowerCase()];
    out += `${cmd}{${tex(match[2])}}`;
    last = match.index + match[0].length;
  }
  if (last < input.length) out += escapePlainTex(input.slice(last));
  return out;
}

export function toBibTeX(metadata) {
  const authors = (metadata.author ?? []).map(a => {
    const group = a.literal || a.name;
    return group ? `{${tex(group)}}` : [tex(a.family), tex(a.given)].filter(Boolean).join(', ');
  }).filter(Boolean).join(' and ');
  const year = (metadata.issued ?? metadata.published ?? metadata['published-print'] ?? metadata.created)?.['date-parts']?.[0]?.[0];
  const first = metadata.author?.[0]?.family ?? metadata.author?.[0]?.literal ?? metadata.author?.[0]?.name ?? 'paper';
  const key = `${first.normalize('NFKD').replace(/[^a-zA-Z0-9]/g, '') || 'paper'}${year ?? ''}${normalizeDOI(metadata.DOI).replace(/[^a-z0-9]/g, '').slice(-8)}`;
  const scalar = value => Array.isArray(value) ? value[0] : value;
  const rawType = metadata.type;
  const type = rawType === 'journal-article' || rawType === 'article-journal' ? 'article'
    : rawType === 'paper-conference' || rawType === 'proceedings-article' ? 'inproceedings'
    : rawType === 'chapter' || rawType === 'book-chapter' ? 'incollection'
    : rawType === 'book' || rawType === 'monograph' ? 'book'
    : 'misc';
  const container = scalar(metadata['container-title']);
  const fields = { author: authors, title: scalar(metadata.title), year };
  if (type === 'article') {
    fields.journal = container;
  } else if (type === 'inproceedings' || type === 'incollection') {
    fields.booktitle = container;
    fields.publisher = metadata.publisher;
  } else if (type === 'book') {
    fields.series = container;
    fields.publisher = metadata.publisher;
  } else {
    fields.howpublished = container;
    fields.publisher = metadata.publisher;
  }
  Object.assign(fields, { volume: metadata.volume, number: metadata.issue, pages: metadata.page, doi: normalizeDOI(metadata.DOI), url: metadata.URL });
  return `@${type}{${key},\n${Object.entries(fields).filter(([, v]) => v !== undefined && v !== '').map(([k, v]) => `  ${k} = {${k === 'author' || k === 'doi' || k === 'url' ? v : k === 'title' ? `{${tex(v)}}` : tex(v)}},`).join('\n')}\n}\n`;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const args = process.argv.slice(2);
  if (args.includes('--help') || !args.some(a => !a.startsWith('--'))) {
    console.log('Usage: node doi_metadata.mjs <DOI-or-URL> [--json]');
    process.exit(args.includes('--help') ? 0 : 2);
  }
  try {
    const metadata = await lookupDOI(args.find(a => !a.startsWith('--')));
    process.stdout.write(args.includes('--json') ? `${JSON.stringify(metadata, null, 2)}\n` : toBibTeX(metadata));
  } catch (error) {
    console.error(`DOI metadata unresolved: ${error.message}`);
    process.exitCode = 1;
  }
}
