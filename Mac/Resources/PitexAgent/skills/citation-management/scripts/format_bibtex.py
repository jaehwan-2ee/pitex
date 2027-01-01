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
import bisect
import html
import os
import re
import sys
import unicodedata
from collections import OrderedDict
from html.entities import html5
from typing import AbstractSet, Dict, List, Optional
from urllib.parse import unquote

sys.path.insert(0, str(__import__("pathlib").Path(__file__).resolve().parent))

from _common import (  # noqa: E402
    FIELD_ORDER,
    STRING_DEFINITION,
    BibTeXParseError,
    _is_outer_braced,
    _looks_like_initials,
    check_output,
    citation_key,
    expand_value,
    format_pages,
    parse_bibtex_document,
    parse_bibtex_file,
    render_entry,
    replace_file,
    write_output,
)

_CROSS_REFERENCE_FIELDS = ('crossref', 'xref')
_RAW_CROSS_REFERENCE = re.compile(r'\b(crossref|xref)\s*=\s*(?=[{"]?([^{}"=]*))', re.IGNORECASE)
_ENTRY_KEY = re.compile(r'@\s*\w+\s*[{(]\s*([^\s,{}]+)\s*,')
# Where only Biber looks for keys, these fields and `xdata=key-field-2` in any other; they are not rewritten.
_BIBER_KEYS = re.compile(r'\b(?:xdata|related|entryset)\s*=\s*(?=[{"]?([^{}"=]*))', re.IGNORECASE)
_XDATA_PART = re.compile(r'\bxdata=(\S+)', re.IGNORECASE)
# A macro that nothing defines, as expand_value writes it. BibTeX and Biber read it as empty.
_UNDEFINED = re.compile(r'\0[^?\0][^\0]*\0')
_HTML_ENTITY = re.compile(r'\\?&\\?(#[0-9]+|#x[0-9a-f]+|[a-z][a-z0-9]*);', re.IGNORECASE)
_AUTHOR_TOKEN = re.compile(r'\\[;&]|&#\w+;|[{};]| & ')
_TEX = re.compile(r'[\\$^_~{}]')
# Fields that must agree even when only one entry has them: they tell works apart or name other entries.
_DECISIVE_FIELDS = ('title', 'author', 'chapter', 'subtitle', 'titleaddon', 'crossref', 'xref', 'xdata', 'ids',
                    'related', 'entryset')
# Fields that databases word differently for one work.
_LOOSE_FIELDS = frozenset('abstract address file isbn issn keywords language location publisher url urldate'.split())
_TYPE_ALIASES = {'conference': 'inproceedings', 'electronic': 'misc', 'online': 'misc', 'www': 'misc'}
# Words that a headline-style title may leave in lower case.
_SMALL_WORDS = frozenset(
    'about across after against among and are before between but during for from into its nor not off onto our out over '
    'per than that the their these this those through toward towards under upon using versus via when where which while '
    'who whose with within without yet'.split())
# Two-letter words that are no symbol of a unit or an element, and longer words that are.
_SHORT_WORDS = frozenset('an by do if is it my of on or so to up we'.split())
_UNIT_WORDS = frozenset('bar cal gal mol rad rem'.split())


def _key_suffix(n: int) -> str:
    """Bijective base-26 suffix for colliding keys (1->b, 25->z, 26->aa)."""
    k = n + 1
    chars: List[str] = []
    while k > 0:
        k, rem = divmod(k - 1, 26)
        chars.append(chr(ord('a') + rem))
    return ''.join(reversed(chars))


def _text(entry: Dict, field: str) -> str:
    """The value of a field as BibTeX reads it: macros and ``#`` expanded, spaces collapsed."""
    value = entry['fields'].get(field, '')
    if field in (entry.get('expr_fields') or ()):
        expanded = expand_value(value, entry.get('macros') or {})
        value = value if expanded is None else expanded
    return ' '.join(value.split())


def _bare_doi(doi: str) -> str:
    """The DOI without its URL prefix."""
    return re.sub(r'https?://(?:dx\.)?doi\.org/|doi:', '', doi, flags=re.IGNORECASE).strip()


def _doi(entry: Dict) -> str:
    """The DOI to compare, however it is written; empty when a macro in it is unknown."""
    text = re.sub(r'[\\{}]', '', _text(entry, 'doi')).lower()
    doi = re.sub(r'(?:https?://)?(?:www\.|dx\.)?doi\.org/|doi:', '', text)
    if 'doi.org/' in text:
        doi = unquote(doi).lower()
    return '' if '\0' in doi else doi.strip().rstrip('.,;')


def _same_title(first: str, second: str) -> bool:
    """True when two titles differ at most in outer braces, a final period and headline capitals.

    Dropping an entry on a wrong match deletes a work, so `C` is not `C++` and
    `{meV}` is not `{MeV}`. Capitals are a matter of style only when one title
    has them on all its words and nothing protects those that differ.
    """
    texts, fixed, wrapped = [], [], []
    for title in (first, second):
        title = title[:-1] if title.endswith('.') else title
        wrapped.append(_is_outer_braced(title))
        while _is_outer_braced(title):
            title = title[1:-1].strip()
        if re.search(r'[\\$^_~]', title):
            texts.append(title)
            fixed.append(None)
            continue
        text, protected, depth = '', set(), 0
        for char in title:
            if char in '{}':
                depth += 1 if char == '{' else -1
                continue
            if depth:
                protected.add(len(text))
            text += char
        texts.append(text)
        fixed.append(protected)
    if texts[0] == texts[1]:
        return True
    if None in fixed or len(texts[0]) != len(texts[1]):
        return False
    differ = {place for place, chars in enumerate(zip(*texts)) if chars[0] != chars[1]}
    headline = 0 if texts[0][min(differ)].isupper() else 1
    if len(differ) < 2 or wrapped[headline] or differ & (fixed[0] | fixed[1]):
        return False
    prose = {}
    for match in re.finditer(r'\b[^\W\d_]{2,}\b', texts[headline]):
        word = match.group(0).lower()
        if match.group(0)[1:].islower() and word not in _UNIT_WORDS and (len(word) > 2 or word in _SHORT_WORDS):
            prose[match.start()] = word
    other = texts[1 - headline]
    return (all(place in prose and texts[headline][place].lower() == other[place] for place in differ)
            and all(texts[headline][place].isupper() or place in fixed[headline] or word in _SMALL_WORDS | _SHORT_WORDS
                    for place, word in prose.items()))


def _name_parts(name: str) -> tuple:
    """Lowercased family name, suffix and given names; initials are one letter each."""
    parts = [part.strip() for part in name.split(',')]
    words = parts[0].split()
    if len(parts) > 1:
        family, given = words, parts[-1].split()
        suffix = parts[1:-1]
    elif len(words) > 1 and _looks_like_initials(words[-1]):
        family, given, suffix = words[:-1], words[-1:], []
    else:
        von = next((place for place, word in enumerate(words) if word[0].islower()), len(words) - 1)
        family, given, suffix = words[von:], words[:von], []
    tokens: List[str] = []
    for word in given:
        if word.lower().strip('.') in ('jr', 'sr', 'ii', 'iii', 'iv'):
            suffix.append(word)
        elif _looks_like_initials(word):
            tokens += word.replace('.', '').lower()
        else:
            tokens += [part for part in re.split(r'[.-]', word.lower()) if part]
    return ' '.join(family).lower(), ' '.join(suffix).lower().replace('.', ''), tokens


def _same_person(first: str, second: str) -> bool:
    """True when two names agree; an initial agrees with a name that starts with it."""
    if first == second:
        return True
    if _TEX.search(first + second):
        return False
    (*rest, given), (*other_rest, other_given) = _name_parts(first), _name_parts(second)
    # A single Korean or Chinese character is a whole name; only letters with a capital are initials.
    return (rest == other_rest and bool(given) == bool(other_given)
            and all(a == b or (1 in (len(a), len(b)) and a[0] == b[0] != a[0].upper())
                    for a, b in zip(given, other_given)))


def _same_people(first: str, second: str) -> bool:
    """True when two name lists agree; `and others` stands for any further names."""
    if first == second:
        return True
    names, open_end = [], []
    for people in (first, second):
        people = re.split(r'\s+and\s+', people, flags=re.IGNORECASE)
        open_end.append(people[-1].lower() == 'others')
        names.append([name for name in people[:len(people) - open_end[-1]] if name])
    short = 0 if len(names[0]) <= len(names[1]) else 1
    return (bool(names[short]) and (len(names[0]) == len(names[1]) or open_end[short])
            and all(_same_person(a, b) for a, b in zip(*names)))


def _same_pages(first: str, second: str) -> bool:
    """True when two page fields agree; one may name the first page only."""
    first, second = format_pages(first), format_pages(second)
    return first == second or first == second.split('--')[0] or second == first.split('--')[0]


def _same_month(first: str, second: str) -> bool:
    """True when two months agree, written as a number, a name or a macro such as ``jan``."""
    names = 'janfebmaraprmayjunjulaugsepoctnovdec'
    first, second = (re.sub(r'[\W_]', '', month).lower() for month in (first, second))
    first, second = (names[3 * int(m) - 3:3 * int(m)] if re.fullmatch('0?[1-9]|1[0-2]', m) else m[:3]
                     for m in (first, second))
    return first == second


_AGREES = {
    'title': _same_title, 'booktitle': _same_title, 'maintitle': _same_title, 'journal': _same_title,
    'author': _same_people, 'editor': _same_people, 'pages': _same_pages, 'month': _same_month,
    'doi': lambda first, second: _bare_doi(first).lower() == _bare_doi(second).lower(),
    'date': lambda first, second: first.startswith(second) or second.startswith(first),
}


def _same_work(first: Dict, second: Dict) -> bool:
    """True when nothing in two entries tells their works apart.

    With one DOI, title and people must agree and so must every other field
    that both have, except those that databases word differently. Without one,
    as for two entries with the same key, only a copy is the same work.
    """
    texts = []
    for entry in (first, second):
        fields = {field: unicodedata.normalize('NFC', _text(entry, field)) for field in entry['fields']}
        if 'journaltitle' in fields:
            fields.setdefault('journal', fields.pop('journaltitle'))
        if 'date' in fields:
            fields.setdefault('year', fields['date'][:4])
        texts.append(fields)
    a, b = texts

    def agree(field: str) -> bool:
        return _AGREES.get(field, str.__eq__)(a.get(field, ''), b.get(field, ''))

    types = {_TYPE_ALIASES.get(entry['type'], entry['type']) for entry in (first, second)}
    if not _doi(first) or _doi(first) != _doi(second) or not a.get('title') or not b.get('title'):
        return len(types) == 1 and a.keys() == b.keys() and all(agree(field) for field in a)
    if len(types) > 1 and 'misc' not in types or not all(agree(field) for field in _DECISIVE_FIELDS):
        return False
    both = {field for field in a if a[field] and b.get(field)} - _LOOSE_FIELDS
    conflicts = {field for field in both if not agree(field)}
    # Databases abbreviate journals: one volume and page speak for one journal.
    return not conflicts or conflicts == {'journal'} and {'volume', 'pages'} <= both


def _keeps_macros(entry: Dict, place: Dict) -> bool:
    """True when the macros of ``entry`` mean the same at ``place``."""
    return (not (entry.get('expr_fields') or entry.get('repeated'))
            or (entry.get('macros') or {}) == (place.get('macros') or {}))


def _same_data(first: Dict, second: Dict) -> bool:
    """True when an entry inherits the same from both."""
    return (all(first.get(part) == second.get(part) for part in ('type', 'fields', 'expr_fields', 'repeated'))
            and _keeps_macros(first, second))


def _cross_references(entry: Dict) -> List[tuple[str, str]]:
    """The fields an entry inherits through, each with the key it names."""
    if entry.get('verbatim'):
        found = []
        for match in _RAW_CROSS_REFERENCE.finditer(entry['raw']):
            value = expand_value(entry['raw'][match.end():], entry.get('macros') or {})
            found.append((match.group(1).lower(), match.group(2) if value is None else value))
    else:
        found = [(field, _text(entry, field)) for field in _CROSS_REFERENCE_FIELDS]
    return [(field, key.strip()) for field, value in found
            for key in _UNDEFINED.sub('', value).split(',') if key.strip()]


def _biber_keys(entry: Dict) -> set[str]:
    """Lowercased keys that only Biber looks for in an entry."""
    raw, macros = entry.get('raw', ''), entry.get('macros') or {}
    keys = []
    for match in _BIBER_KEYS.finditer(raw):
        value = expand_value(raw[match.end():], macros)
        keys += _UNDEFINED.sub('', match.group(1) if value is None else value).split(',')
    values = [raw, *(_text(entry, field) for field in entry.get('expr_fields') or ())]
    for part in _XDATA_PART.findall(' '.join(values)):
        # The key may have hyphens too, so every beginning can be the key.
        words = part.split('-')
        keys += ['-'.join(words[:end]) for end in range(1, len(words))]
    return {key.strip().lower() for key in keys if key.strip()}


def _unknown_reference(non_entries: List[str], entries: List[Dict]) -> str:
    """The first key or entry whose cross-reference only BibTeX or only Biber can follow."""
    named = set()
    for entry in entries:
        keys = {key.lower() for _, key in _cross_references(entry)}
        if any('\0' in key for key in keys | _biber_keys(entry)):
            return entry['key']
        named |= keys
    # BibTeX reads an entry inside a comment, Biber does not.
    return next((key for block in non_entries for key in _ENTRY_KEY.findall(block) if key.lower() in named), '')


def _keys_in_blocks(non_entries: List[str]) -> set[str]:
    """Lowercased keys of entries inside comments and unparsed blocks, and those they refer to."""
    return {
        key.strip().lower()
        for block in non_entries
        for key in [*_ENTRY_KEY.findall(block), *(match.group(2) for match in _RAW_CROSS_REFERENCE.finditer(block))]
    }


def _unsettled_keys(entries: List[Dict]) -> set[str]:
    """Lowercased keys under which BibTeX and Biber may inherit from different entries.

    BibTeX ignores case and takes the first entry behind the child, Biber takes
    the first one in the file. Entries with such a key are neither renamed nor merged.
    """
    same_key: Dict[str, List[Dict]] = {}
    for entry in entries:
        same_key.setdefault(entry['key'].lower(), []).append(entry)
    unsettled = set()
    for targets in _reference_targets(entries):
        for (field, key), target in targets.items():
            others = same_key[key]
            if (len({other['key'] for other in others}) > 1
                    or field == 'crossref' and not _same_data(others[0], entries[target])):
                unsettled.add(key)
    return unsettled


def _pinned_keys(entries: List[Dict]) -> set[str]:
    """Lowercased keys that must stay: unsettled ones, those used in text that is not rewritten, @xdata and @set."""
    pinned = _unsettled_keys(entries)
    for entry in entries:
        pinned |= _biber_keys(entry)
        if entry['type'] in ('xdata', 'set'):
            pinned.add(entry['key'].lower())
        if entry.get('verbatim'):
            pinned.update([entry['key'].lower(), *(key.lower() for _, key in _cross_references(entry))])
        elif entry.get('repeated'):
            repeated = dict(entry, verbatim=True, raw=',\n'.join(entry['repeated']))
            pinned.update(key.lower() for _, key in _cross_references(repeated))
    return pinned


def _reference_targets(entries: List[Dict]) -> List[Dict[tuple[str, str], int]]:
    """For each entry, the index of the entry that every field and lowercased key in it stands for.

    BibTeX inherits from the first entry with that key behind the child; when
    none is there, the first one in the file is meant. Only Biber reads ``xref``,
    which always means the first one in the file.
    """
    places: Dict[str, List[int]] = {}
    for index, entry in enumerate(entries):
        places.setdefault(entry['key'].lower(), []).append(index)
    targets: List[Dict[tuple[str, str], int]] = []
    for index, entry in enumerate(entries):
        found = {}
        for field, key in _cross_references(entry):
            same_key = places.get(key.lower())
            if same_key:
                behind = bisect.bisect_right(same_key, index) if field == 'crossref' else 0
                found[field, key.lower()] = same_key[behind if behind < len(same_key) else 0]
        targets.append(found)
    return targets


def _point_references(entry: Dict, targets: Dict[tuple[str, str], int], old_keys: List[str],
                      new_keys: List[str]) -> None:
    """Write the new keys of an entry's ``crossref`` and ``xref`` targets, in place of a macro too."""
    if entry.get('verbatim') or all(old_keys[target] == new_keys[target] for target in targets.values()):
        return
    named = _cross_references(entry)
    entry['fields'] = OrderedDict(entry['fields'])
    for field in {field for field, _ in targets}:
        moved = [targets.get((field, key.lower())) for name, key in named if name == field]
        if any(target is not None and old_keys[target] != new_keys[target] for target in moved):
            keys = [key for name, key in named if name == field]
            entry['fields'][field] = ', '.join(
                key if target is None or old_keys[target] == new_keys[target] else new_keys[target]
                for key, target in zip(keys, moved))
            entry['expr_fields'] = set(entry.get('expr_fields') or ()) - {field}


def _inherited(entries: List[Dict]) -> Dict[int, Dict]:
    """What each entry inherits from, and how many entries with that key stand behind it.

    BibTeX reports an error unless that is one.
    """
    places: Dict[str, List[int]] = {}
    for index, entry in enumerate(entries):
        places.setdefault(entry['key'].lower(), []).append(index)
    return {
        id(entry): {
            (field, key): ((entries[target]['type'], entries[target]['fields']),
                           len(places[key]) - bisect.bisect_right(places[key], index) if field == 'crossref' else 1)
            for (field, key), target in targets.items()
        }
        for index, (entry, targets) in enumerate(zip(entries, _reference_targets(entries)))
    }


def _keeps_inheritance(entries: List[Dict], ordered: List[Dict]) -> bool:
    """True when every entry inherits the same in the new order, and BibTeX finds its parent as well as before."""
    before, after = _inherited(entries), _inherited(ordered)
    return all(
        parent == after[entry][name][0] and after[entry][name][1] in (1, behind)
        for entry, parents in before.items() for name, (parent, behind) in parents.items()
    )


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
            fields['doi'] = _bare_doi(fields['doi'])

        # Fix author separators (semicolon or ampersand to 'and')
        if 'author' in fields and 'author' not in expr_fields:
            fields['author'] = _fix_authors(fields['author'])

        fixed['fields'] = fields
        fixed['expr_fields'] = expr_fields
        return fixed

    def deduplicate_entries(self, entries: List[Dict], kept_keys: AbstractSet[str] = frozenset()) -> List[Dict]:
        """
        Remove duplicate entries: the same DOI or citation key, and the same work.
        When in doubt both stay, and a shared DOI is reported.

        The first entry of a work stays. When an entry behind it inherits from
        one of the copies, it moves behind that entry, where BibTeX finds it.
        Copies stay when merging them would change what an entry inherits.

        Args:
            entries: List of entry dictionaries
            kept_keys: Lowercased keys that text outside the entries uses

        Returns:
            List of unique entries
        """
        old_keys = [entry['key'] for entry in entries]
        targets = _reference_targets(entries)
        pinned = _pinned_keys(entries) | kept_keys
        unsettled = _unsettled_keys(entries)
        unread = unsettled | kept_keys | {entry['key'].lower() for entry in entries if entry.get('verbatim')}

        # The entry that stays for each one.
        stays = list(range(len(entries)))
        copies: Dict[int, List[int]] = {}
        by_key: Dict[str, List[int]] = {}
        by_doi: Dict[str, List[int]] = {}
        shared: Dict[int, List[int]] = {}
        for index, entry in enumerate(entries):
            if entry.get('verbatim'):
                continue
            key, doi = entry['key'], _doi(entry)
            same_key = by_key.setdefault(key, [])
            same_doi = by_doi.setdefault(doi, []) if doi else []
            # A copy with less detail agrees with two works: all copies must agree with each other.
            first = next((other for other in same_key + same_doi if old_keys[other].lower() not in unsettled
                          and all(_same_work(entry, entries[copy]) for copy in [other, *copies.get(other, ())])), None)
            if first is not None and key.lower() in pinned and (key != old_keys[first] or key.lower() in unread):
                first = None
            if first is not None:
                stays[index] = first
                copies.setdefault(first, []).append(index)
                continue
            shared[index] = list(same_doi)
            same_key.append(index)
            same_doi.append(index)

        # BibTeX finds a target only behind the entry that names it.
        readers: Dict[int, List[int]] = {}
        for index, found in enumerate(targets):
            for target in found.values():
                readers.setdefault(target, []).append(index)
        moved: Dict[int, int] = {}
        unmerged: set[int] = set()
        # An entry that inherits itself never moves, so those behind which others move are settled first.
        for first in sorted(copies, key=lambda index: not targets[index]):
            entry = entries[first]
            uses = [
                (reader, target)
                for target in [first, *copies[first]] for reader in readers.get(target, ())
                if reader != first and stays[reader] == reader
            ]
            differ = {target for _, target in uses if target != first and not _same_data(entry, entries[target])}
            behind = [(reader, target) for reader, target in uses if reader > first and target not in differ]
            if behind:
                last = max(behind)[0]
                if not targets[first] and _keeps_macros(entry, entries[last]):
                    moved[first] = last
                else:
                    differ.update(target for _, target in behind if target != first)
            for index in differ:
                stays[index] = index
            unmerged |= differ

        # A second work or an unmerged copy with the same key gets a key of its own.
        new_keys = list(old_keys)
        taken: set[str] = set()
        used = {key.lower() for key in old_keys}
        for index, key in enumerate(old_keys):
            if stays[index] != index or entries[index].get('verbatim'):
                continue
            if key in taken and key.lower() not in pinned:
                suffix_index = 1
                while f'{key}{_key_suffix(suffix_index)}'.lower() in used:
                    suffix_index += 1
                new_keys[index] = f'{key}{_key_suffix(suffix_index)}'
                print(f'Citation key {key} used twice with different content: the later entry is now {new_keys[index]}',
                      file=sys.stderr)
            taken.add(new_keys[index])
            used.add(new_keys[index].lower())
        for index, first in enumerate(stays):
            new_keys[index] = new_keys[first]

        seen_keys: set[str] = set()
        notes: List[str] = []
        trailing: List[str] = []
        unique_entries: List[tuple] = []
        for index, entry in enumerate(entries):
            key, kept = old_keys[index], new_keys[index]
            # BibTeX and Biber cite the first entry with a key.
            cited = key not in seen_keys
            seen_keys.add(key)
            if stays[index] != index:
                if cited and key != kept:
                    print(f'Duplicate entry dropped: {key} -> {kept} (same DOI {_doi(entry)} and title); '
                          f'change every citation of {key} to {kept}', file=sys.stderr)
                else:
                    print(f'Duplicate entry dropped: {key} (the entry {kept} stays)', file=sys.stderr)
                # Notes beside a dropped entry are the author's: keep them.
                notes += [entry[part] for part in ('leading', 'trailing') if entry.get(part)]
                continue
            if index in unmerged:
                print(f'Duplicate entry kept: {kept}; merging it would change an entry that refers to it', file=sys.stderr)
            elif shared.get(index):
                others = ', '.join(new_keys[other] for other in shared[index])
                print(f'Shared DOI {_doi(entry)}: {kept} kept beside {others}; check the DOI and the titles',
                      file=sys.stderr)
            entry = dict(entry, key=kept)
            _point_references(entry, targets[index], old_keys, new_keys)
            if notes:
                entry['leading'] = '\n'.join(notes + ([entry['leading']] if entry.get('leading') else []))
                notes = []
            if entry.get('trailing'):
                trailing.append(entry.pop('trailing'))
            if index in moved:
                entry['non_entries_before'] = entries[moved[index]]['non_entries_before']
                entry['macros'] = entries[moved[index]].get('macros')
            unique_entries.append((moved.get(index, index), index in moved, index, entry))

        result = [entry for *_, entry in sorted(unique_entries, key=lambda item: item[:3])]
        if notes + trailing and result:
            result[-1]['trailing'] = '\n'.join(notes + trailing)
        return result

    def rekey_entries(self, entries: List[Dict], kept_keys: AbstractSet[str] = frozenset()) -> List[Dict]:
        """Rewrite citation keys to this skill's shared scheme.

        Entries pulled from different sources arrive with different key
        conventions, which hides duplicates. Collisions between genuinely
        distinct papers get a letter suffix (b..z, aa..). Cross-references
        in ``crossref`` and ``xref`` are updated to match the new keys. An
        entry that is written back verbatim, one it refers to, and one that
        BibTeX and Biber find under different entries keeps its key. So do
        ``@xdata``, ``@set``, what only Biber looks for, and ``kept_keys``,
        the lowercased keys that text outside the entries uses.
        """
        used: Dict[str, int] = {}
        pinned = _pinned_keys(entries) | kept_keys
        # BibTeX takes keys that differ only in case for one.
        assigned = {entry['key'].lower() for entry in entries if entry['key'].lower() in pinned} | kept_keys
        old_keys = [entry['key'] for entry in entries]
        new_keys = list(old_keys)
        renamed: Dict[str, List[int]] = {}

        for index, entry in enumerate(entries):
            if entry['key'].lower() in pinned:
                continue
            # An exact copy of an entry keeps sharing its key.
            same_key = renamed.setdefault(entry['key'], [])
            copy = next((other for other in same_key
                         if _same_work(entry, entries[other]) and _same_data(entry, entries[other])), None)
            if copy is not None:
                new_keys[index] = new_keys[copy]
                continue
            same_key.append(index)
            fields = entry['fields']
            base = citation_key(
                fields.get('author', ''),
                fields.get('year', ''),
                fields.get('title', ''),
            )
            if base.lower() in used or base.lower() in assigned:
                count = used.get(base.lower(), 0) + 1
                new_key = f'{base}{_key_suffix(count)}'
                while new_key.lower() in assigned:
                    count += 1
                    new_key = f'{base}{_key_suffix(count)}'
                used[base.lower()] = count
            else:
                used[base.lower()] = 0
                new_key = base

            assigned.add(new_key.lower())
            if new_key != entry['key']:
                print(f'Citation key renamed: {entry["key"]} -> {new_key}', file=sys.stderr)
            new_keys[index] = new_key

        rekeyed = [dict(entry, key=key) for entry, key in zip(entries, new_keys)]
        for entry, targets in zip(rekeyed, _reference_targets(entries)):
            _point_references(entry, targets, old_keys, new_keys)
        return rekeyed

    def sort_entries(self, entries: List[Dict], sort_by: str = 'key', descending: bool = False) -> List[Dict]:
        """
        Sort entries by specified field, keeping crossref/xref targets after
        entries that reference them and entries with one key, which BibTeX
        compares without case, in their order.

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
            referenced = {key.lower() for entry in remaining for _, key in _cross_references(entry)}
            non_targets = [e for e in remaining if e['key'].lower() not in referenced]
            if not non_targets:
                ordered.extend(remaining)
                break
            ordered.extend(non_targets)
            remaining = [e for e in remaining if e['key'].lower() in referenced]
        same_key: Dict[str, List[Dict]] = {}
        for entry in entries:
            same_key.setdefault(entry['key'].lower(), []).append(entry)
        return [same_key[entry['key'].lower()].pop(0) for entry in ordered]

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

        unknown = _unknown_reference(non_entries, entries) if rekey or deduplicate or sort_by else ''
        if unknown:
            print(f'Warning: {unknown}: BibTeX and Biber read this cross-reference differently; '
                  'keys, duplicates and order were left as they are', file=sys.stderr)
            rekey = deduplicate = False
            sort_by = None
        kept_keys = _keys_in_blocks(non_entries)

        # Rekey before deduplicating, so cross-source duplicates collapse.
        if rekey:
            print('Rewriting citation keys...', file=sys.stderr)
            entries = self.rekey_entries(entries, kept_keys)

        # Deduplicate
        if deduplicate:
            print('Removing duplicates...', file=sys.stderr)
            original_count = len(entries)
            entries = self.deduplicate_entries(entries, kept_keys)
            removed = original_count - len(entries)
            if removed > 0:
                print(f'Removed {removed} duplicate(s)', file=sys.stderr)

        trailing = entries[-1].pop('trailing', None) if entries else None

        # Sorting moves every @string to the top, where the last definition of
        # a macro would replace the earlier ones for all entries.
        macros: Dict[str, str] = {}
        for name, value in [(match.group(1), block[match.end():]) for block in non_entries if sort_by
                            for match in STRING_DEFINITION.finditer(block)]:
            if macros.setdefault(name.lower(), value) != value:
                print(f'Warning: @string {name} has two definitions; entries were not sorted', file=sys.stderr)
                sort_by = None
                break
        for entry in entries if sort_by else ():
            # A name such as `jan` means something else until the file defines it.
            early = next((name for name in re.findall(r'[=#]\s*([^\s"#%\'(),={}]+)', entry['raw'].lower())
                          if name in macros and name not in entry['macros']), None)
            if early:
                print(f'Warning: @string {early} is defined after {entry["key"]} uses it; entries were not sorted',
                      file=sys.stderr)
                sort_by = None
                break

        # Sort
        if sort_by:
            print(f'Sorting by {sort_by}...', file=sys.stderr)
            ordered = self.sort_entries(entries, sort_by, descending)
            if _keeps_inheritance(entries, ordered):
                entries = ordered
            else:
                print('Warning: an entry would lose its parent; entries were not sorted', file=sys.stderr)
                sort_by = None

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
