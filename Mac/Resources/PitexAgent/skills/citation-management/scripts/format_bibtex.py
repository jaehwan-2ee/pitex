#!/usr/bin/env python3
"""
BibTeX Formatter and Cleaner
Format, clean, sort, and deduplicate BibTeX files.

Writing is opt-in: pass --output to write a new file, or --in-place to
replace the input. Neither flag prints the result to stdout and leaves the
input untouched. An existing --output file is never overwritten.
"""

from __future__ import annotations

import argparse
import html
import os
import re
import sys
import unicodedata
from collections import OrderedDict
from html.entities import html5
from typing import Dict, List, Optional

sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parent))

from _common import (  # noqa: E402
    FIELD_ORDER,
    BibTeXParseError,
    check_output,
    citation_key,
    format_pages,
    parse_bibtex_document,
    parse_bibtex_file,
    render_entry,
    replace_file,
    write_output,
)

_CROSS_REFERENCE_FIELDS = ('crossref', 'xref')
_RAW_CROSS_REFERENCE = re.compile(r'\b(?:crossref|xref)\s*=\s*[{"]?([^{}"=]*)', re.IGNORECASE)
_HTML_ENTITY = re.compile(r'\\?&\\?(#[0-9]+|#x[0-9a-f]+|[a-z][a-z0-9]*);', re.IGNORECASE)
_AUTHOR_TOKEN = re.compile(r'\\[;&]|&#\w+;|[{};]| & ')
_STRING_NAME = re.compile(r'@\s*string\s*[{(]\s*([^\s"#%\'(),={}]+)\s*=', re.IGNORECASE)


def _key_suffix(n: int) -> str:
    """Bijective base-26 suffix for colliding keys (1->b, 25->z, 26->aa)."""
    k = n + 1
    chars: List[str] = []
    while k > 0:
        k, rem = divmod(k - 1, 26)
        chars.append(chr(ord('a') + rem))
    return ''.join(reversed(chars))


def _normalize_title(title: str) -> str:
    """Unicode-aware title normalization for duplicate key checks."""
    decomposed = unicodedata.normalize('NFKD', title or '')
    stripped = ''.join(ch for ch in decomposed if not unicodedata.combining(ch)).casefold()
    tokens = ''.join(ch if ch.isalnum() else ' ' for ch in stripped)
    return ' '.join(tokens.split())


def _same_work(first: Dict, second: Dict) -> bool:
    """True when two entries carry the same title (and chapter, if any)."""
    a, b = first['fields'], second['fields']
    title = _normalize_title(a.get('title', ''))
    if not title:
        return a == b
    return title == _normalize_title(b.get('title', '')) and a.get('chapter') == b.get('chapter')


def _cross_references(entry: Dict) -> List[str]:
    """Lowercased keys an entry inherits from."""
    if entry.get('verbatim'):
        values = _RAW_CROSS_REFERENCE.findall(entry['raw'])
    else:
        values = [entry['fields'].get(field, '') for field in _CROSS_REFERENCE_FIELDS]
    return [key.strip().lower() for value in values for key in value.split(',') if key.strip()]


def _pinned_keys(entries: List[Dict]) -> set[str]:
    """Lowercased keys that must stay: used in entries that are not rewritten."""
    return {
        key
        for entry in entries if entry.get('verbatim')
        for key in [entry['key'].lower(), *_cross_references(entry)]
    }


def _rename_cross_references(entries: List[Dict], key_map: Dict[str, str]) -> None:
    """Point ``crossref`` and ``xref`` at the new keys (old keys lowercased)."""
    for entry in entries:
        if entry.get('verbatim') or not any(key in key_map for key in _cross_references(entry)):
            continue
        fields = OrderedDict(entry['fields'])
        for field in _CROSS_REFERENCE_FIELDS:
            if field in fields and field not in (entry.get('expr_fields') or ()):
                parts = [part.strip() for part in fields[field].split(',') if part.strip()]
                fields[field] = ', '.join(key_map.get(part.lower(), part) for part in parts)
        entry['fields'] = fields


def _decode_entity(match: 're.Match[str]') -> str:
    """One HTML entity as BibTeX text; an unknown one stays."""
    name = match.group(1)
    char = html.unescape(f'&{name};') if name.startswith('#') else html5.get(f'{name};', '')
    if char == '&':
        # A free-standing `&` separates authors, see _fix_authors.
        around = match.string[max(0, match.start() - 1):match.start()] + match.string[match.end():match.end() + 1]
        return '&' if around == '  ' else r'\&'
    if not char or any(c in '{}\\^~' for c in char):
        return match.group(0)
    return re.sub(r'([%#_$])', r'\\\1', char)


def _fix_authors(author: str) -> str:
    """Separate authors with ``and``; `;` and `&` inside braces are text."""
    author = _HTML_ENTITY.sub(_decode_entity, re.sub(r'\s+', ' ', author)).strip('; ')
    depth = 0

    def token(match: 're.Match[str]') -> str:
        nonlocal depth
        text = match.group(0)
        depth += (text == '{') - (text == '}')
        if text in (';', ' & '):
            if depth == 0:
                return ' and '
            return r' \& ' if text == ' & ' else text
        return text

    author = _AUTHOR_TOKEN.sub(token, author)
    # Clean up multiple 'and's
    author = re.sub(r'(\s+and)+(?=\s)', ' and', author)
    return re.sub(r'\s+', ' ', author).strip()


class BibTeXFormatter:
    """Format and clean BibTeX entries."""

    def __init__(self):
        # Standard field order for readability
        self.field_order = list(FIELD_ORDER)

    def parse_bibtex_file(self, filepath: str) -> List[Dict]:
        """
        Parse BibTeX file and extract entries.

        Args:
            filepath: Path to BibTeX file

        Returns:
            List of entry dictionaries
        """
        return parse_bibtex_file(filepath)

    def format_entry(self, entry: Dict) -> str:
        """
        Format a single BibTeX entry.

        Args:
            entry: Entry dictionary

        Returns:
            Formatted BibTeX string
        """
        if entry.get('verbatim'):
            rendered = entry['raw']
        else:
            rendered = render_entry(
                entry['type'],
                entry['key'],
                entry['fields'],
                expr_fields=entry.get('expr_fields'),
                preserve_empty=True,
            )
        if entry.get('repeated') and not entry.get('verbatim'):
            rendered = ',\n  '.join([rendered[:-len('\n}')], *entry['repeated']]) + '\n}'
        leading = entry.get('leading')
        return f'{leading}\n{rendered}' if leading else rendered

    def fix_common_issues(self, entry: Dict) -> Dict:
        """
        Fix common formatting issues in entry.

        Args:
            entry: Entry dictionary

        Returns:
            Fixed entry dictionary
        """
        fixed = dict(entry)
        fields = OrderedDict(entry['fields'])
        expr_fields = set(entry.get('expr_fields') or ())

        # Normalise page ranges: strip `pp.`, use an en-dash range, and expand
        # abbreviated end pages. Idempotent, unlike a blanket hyphen replace.
        if 'pages' in fields and 'pages' not in expr_fields:
            fields['pages'] = format_pages(fields['pages'])

        # Fix DOI (remove URL prefix if present)
        if 'doi' in fields and 'doi' not in expr_fields:
            doi = fields['doi']
            doi = doi.replace('https://doi.org/', '')
            doi = doi.replace('http://doi.org/', '')
            doi = doi.replace('https://dx.doi.org/', '')
            doi = doi.replace('http://dx.doi.org/', '')
            doi = doi.replace('doi:', '')
            fields['doi'] = doi.strip()

        # Fix author separators (semicolon or ampersand to 'and')
        if 'author' in fields and 'author' not in expr_fields:
            fields['author'] = _fix_authors(fields['author'])

        fixed['fields'] = fields
        fixed['expr_fields'] = expr_fields
        return fixed

    def deduplicate_entries(self, entries: List[Dict]) -> List[Dict]:
        """
        Remove duplicate entries: the same DOI or citation key, and the same title.

        Args:
            entries: List of entry dictionaries

        Returns:
            List of unique entries
        """
        by_doi: Dict[str, List[Dict]] = {}
        by_key: Dict[str, Dict] = {}
        all_keys = {entry['key'] for entry in entries}
        pinned = _pinned_keys(entries)
        children: Dict[str, List[int]] = {}
        for index, entry in enumerate(entries):
            for target in _cross_references(entry):
                children.setdefault(target, []).append(index)
        places: Dict[int, int] = {}
        seen_keys: set[str] = set()
        key_map: Dict[str, str] = {}
        notes: List[str] = []
        unique_entries: List[Dict] = []

        for index, entry in enumerate(entries):
            doi = entry['fields'].get('doi', '').strip().lower()
            key = entry['key']
            # BibTeX cites the first entry with a key.
            cited = key.lower() not in seen_keys
            seen_keys.add(key.lower())
            same_doi = by_doi.get(doi, []) if doi else []
            kept = by_key.get(key)
            if kept is None or not _same_work(entry, kept):
                kept = next((other for other in same_doi if _same_work(entry, other)), None)
            if entry.get('verbatim'):
                kept = None
            if kept is not None:
                # BibTeX finds a cross-reference only behind the entry that names it.
                behind = [child for child in children.get(key.lower(), ()) if child >= places[id(kept)]]
                if key != kept['key']:
                    if behind or key.lower() in pinned:
                        kept = None
                elif behind and behind[0] < index:
                    unique_entries = [other for other in unique_entries if other is not kept] + [kept]
                    kept['non_entries_before'] = entry['non_entries_before']
                    places[id(kept)] = index

            if kept is not None:
                if cited and key != kept['key']:
                    key_map[key.lower()] = kept['key']
                    print(f'Duplicate entry dropped: {key} -> {kept["key"]} (same DOI {doi} and title); '
                          f'change every citation of {key} to {kept["key"]}', file=sys.stderr)
                else:
                    print(f'Duplicate entry dropped: {key} (the entry {kept["key"]} stays)', file=sys.stderr)
                # Notes beside a dropped entry are the author's: keep them.
                notes += [entry[part] for part in ('leading', 'trailing') if entry.get(part)]
                continue

            entry = dict(entry)
            if notes:
                entry['leading'] = '\n'.join(notes + ([entry['leading']] if entry.get('leading') else []))
                notes = []
            unique_entries.append(entry)
            places[id(entry)] = index
            if entry.get('verbatim'):
                continue
            if same_doi:
                shared = ', '.join(other['key'] for other in same_doi)
                print(f'Shared DOI {doi}: {key} kept beside {shared}; check the DOI and the titles', file=sys.stderr)
            if key in by_key:
                suffix_index = 1
                new_key = f'{key}{_key_suffix(suffix_index)}'
                while new_key in by_key or new_key in all_keys:
                    suffix_index += 1
                    new_key = f'{key}{_key_suffix(suffix_index)}'
                print(f'Citation key {key} used twice with different titles: the later entry is now {new_key}',
                      file=sys.stderr)
                entry['key'] = key = new_key
            by_key[key] = entry
            if doi:
                by_doi.setdefault(doi, []).append(entry)

        if notes and unique_entries:
            unique_entries[-1]['trailing'] = '\n'.join(notes)
        _rename_cross_references(unique_entries, key_map)
        return unique_entries

    def rekey_entries(self, entries: List[Dict]) -> List[Dict]:
        """Rewrite citation keys to this skill's shared scheme.

        Entries pulled from different sources arrive with different key
        conventions, which hides duplicates. Collisions between genuinely
        distinct papers get a letter suffix (b..z, aa..). Cross-references
        in ``crossref`` and ``xref`` are updated to match the new keys. An
        entry that is written back verbatim, and one it refers to, keeps its key.
        """
        rekeyed = []
        used: Dict[str, int] = {}
        pinned = _pinned_keys(entries)
        assigned = {entry['key'] for entry in entries if entry['key'].lower() in pinned}
        key_map: Dict[str, str] = {}

        for entry in entries:
            if entry['key'].lower() in pinned:
                rekeyed.append(dict(entry))
                continue
            fields = entry['fields']
            base = citation_key(
                fields.get('author', ''),
                fields.get('year', ''),
                fields.get('title', ''),
            )
            if base in used or base in assigned:
                count = used.get(base, 0) + 1
                new_key = f'{base}{_key_suffix(count)}'
                while new_key in assigned:
                    count += 1
                    new_key = f'{base}{_key_suffix(count)}'
                used[base] = count
            else:
                used[base] = 0
                new_key = base

            assigned.add(new_key)
            if new_key != entry['key']:
                print(f'Citation key renamed: {entry["key"]} -> {new_key}', file=sys.stderr)
            key_map.setdefault(entry['key'].lower(), new_key)
            updated = dict(entry)
            updated['key'] = new_key
            rekeyed.append(updated)

        _rename_cross_references(rekeyed, key_map)
        return rekeyed

    def sort_entries(self, entries: List[Dict], sort_by: str = 'key', descending: bool = False) -> List[Dict]:
        """
        Sort entries by specified field, keeping crossref/xref targets after
        entries that reference them.

        Args:
            entries: List of entry dictionaries
            sort_by: Field to sort by ('key', 'year', 'author', 'title')
            descending: Sort in descending order

        Returns:
            Sorted list of entries
        """
        def get_sort_key(entry: Dict) -> str:
            if sort_by == 'year':
                # Zero-pad so string comparison orders numerically, and push
                # undated entries to the end.
                year = entry['fields'].get('year', '')
                digits = re.sub(r'[^0-9]', '', year)
                return digits.zfill(4) if digits else '9999'
            if sort_by == 'author':
                author = entry['fields'].get('author', '')
                if not author:
                    return 'zzz'
                first = author.split(' and ')[0]
                if ',' in first:
                    return first.split(',')[0].strip().lower()
                words = first.split()
                return words[-1].lower() if words else 'zzz'
            if sort_by == 'title':
                return entry['fields'].get('title', '').lower()
            return entry['key'].lower()

        remaining = sorted(entries, key=get_sort_key, reverse=descending)
        ordered: List[Dict] = []
        while remaining:
            referenced = {key for entry in remaining for key in _cross_references(entry)}
            non_targets = [e for e in remaining if e['key'].lower() not in referenced]
            if not non_targets:
                ordered.extend(remaining)
                break
            ordered.extend(non_targets)
            remaining = [e for e in remaining if e['key'].lower() in referenced]
        return ordered

    def format_file(self, filepath: str, output: Optional[str] = None,
                    deduplicate: bool = False, sort_by: Optional[str] = None,
                    descending: bool = False, fix_issues: bool = True,
                    rekey: bool = False) -> Optional[str]:
        """
        Format entire BibTeX file.

        Args:
            filepath: Input BibTeX file
            output: New output file, the input file itself to replace it, or
                None to return the formatted text
            deduplicate: Remove duplicates
            sort_by: Field to sort by
            descending: Sort in descending order
            fix_issues: Fix common formatting issues
            rekey: Rewrite citation keys to the shared scheme

        Returns:
            The formatted BibTeX text, or None when nothing was parsed.
        """
        print(f'Parsing {filepath}...', file=sys.stderr)
        try:
            with open(filepath, 'r', encoding='utf-8') as handle:
                raw_content = handle.read()
            byte_order_mark = '\ufeff' if raw_content.startswith('\ufeff') else ''
            warnings: List[str] = []
            non_entries, entries = parse_bibtex_document(
                raw_content[len(byte_order_mark):], strict=True, warnings=warnings)
        except (OSError, UnicodeDecodeError) as error:
            print(f'Error reading file: {error}', file=sys.stderr)
            return None
        except BibTeXParseError as error:
            print(f'Parse error in {filepath}: {error}', file=sys.stderr)
            return None

        if not entries and not non_entries:
            print('No entries found', file=sys.stderr)
            return None

        print(f'Found {len(entries)} entries', file=sys.stderr)
        for warning in warnings:
            print(f'Warning: {warning}', file=sys.stderr)

        # Fix common issues
        if fix_issues:
            print('Fixing common issues...', file=sys.stderr)
            entries = [self.fix_common_issues(e) for e in entries]

        # Rekey before deduplicating, so cross-source duplicates collapse.
        if rekey:
            print('Rewriting citation keys...', file=sys.stderr)
            entries = self.rekey_entries(entries)

        # Deduplicate
        if deduplicate:
            print('Removing duplicates...', file=sys.stderr)
            original_count = len(entries)
            entries = self.deduplicate_entries(entries)
            removed = original_count - len(entries)
            if removed > 0:
                print(f'Removed {removed} duplicate(s)', file=sys.stderr)

        trailing = entries[-1].pop('trailing', None) if entries else None

        # Sorting moves every @string to the top, where the last definition of
        # a macro would replace the earlier ones for all entries.
        macros: Dict[str, str] = {}
        for block in non_entries if sort_by else ():
            match = _STRING_NAME.search(block)
            if match and macros.setdefault(match.group(1).lower(), block[match.end():]) != block[match.end():]:
                print(f'Warning: @string {match.group(1)} has two definitions; entries were not sorted', file=sys.stderr)
                sort_by = None
                break

        # Sort
        if sort_by:
            print(f'Sorting by {sort_by}...', file=sys.stderr)
            entries = self.sort_entries(entries, sort_by, descending)

        # Format entries, preserving all other blocks verbatim: at their place,
        # or ahead of the entries when those were sorted
        print('Formatting entries...', file=sys.stderr)
        formatted_blocks: List[str] = []
        placed = 0
        for entry in entries:
            before = len(non_entries) if sort_by else entry['non_entries_before']
            formatted_blocks += non_entries[placed:before]
            placed = before
            formatted_blocks.append(self.format_entry(entry))
        formatted_blocks += non_entries[placed:]
        if trailing:
            formatted_blocks.append(trailing)
        output_content = byte_order_mark + '\n\n'.join(formatted_blocks) + '\n'

        if output is None:
            return output_content

        if output != filepath:
            write_output(output, output_content)
        else:
            try:
                replace_file(filepath, output_content.replace('\n', os.linesep).encode('utf-8'))
            except OSError as e:
                print(f'Error writing file, nothing was changed: {e}', file=sys.stderr)
                sys.exit(1)
        print(f'Successfully wrote {len(entries)} entries to {output}', file=sys.stderr)

        return output_content


def main():
    """Command-line interface."""
    parser = argparse.ArgumentParser(
        description='Format, clean, sort, and deduplicate BibTeX files',
        epilog='Example: python format_bibtex.py references.bib -o clean.bib --deduplicate --sort year'
    )

    parser.add_argument(
        'file',
        help='BibTeX file to format'
    )

    parser.add_argument(
        '-o', '--output',
        help='Write the result to this new file (never overwrites an existing one)'
    )

    parser.add_argument(
        '--in-place',
        action='store_true',
        help='Replace the input file (mutually exclusive with --output)'
    )

    parser.add_argument(
        '--deduplicate', '--remove-duplicates',
        dest='deduplicate',
        action='store_true',
        help='Remove duplicate entries'
    )

    parser.add_argument(
        '--rekey',
        action='store_true',
        help="Rewrite citation keys to this skill's shared scheme before deduplicating"
    )

    parser.add_argument(
        '--sort',
        choices=['key', 'year', 'author', 'title'],
        help='Sort entries by field'
    )

    parser.add_argument(
        '--descending',
        action='store_true',
        help='Sort in descending order'
    )

    parser.add_argument(
        '--no-fix',
        action='store_true',
        help='Do not fix common issues'
    )

    args = parser.parse_args()

    if args.output and args.in_place:
        parser.error('--output and --in-place are mutually exclusive')

    if args.output:
        check_output(args.output)
    destination = args.file if args.in_place else args.output

    # Format file
    formatter = BibTeXFormatter()
    result = formatter.format_file(
        args.file,
        output=destination,
        deduplicate=args.deduplicate,
        sort_by=args.sort,
        descending=args.descending,
        fix_issues=not args.no_fix,
        rekey=args.rekey,
    )

    if result is None:
        sys.exit(1)

    # Without a destination the input is left alone and the result goes to
    # stdout, so a mistaken invocation cannot destroy a bibliography.
    if destination is None:
        print(result, end='')


if __name__ == '__main__':
    main()
