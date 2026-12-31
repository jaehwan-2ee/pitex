#!/usr/bin/env python3
"""Shared BibTeX parsing and rendering for the citation-management scripts.

Standard library only.

The parser here is brace-depth aware. That matters more than it sounds: a
regular expression of the form ``\\{([^}]*)\\}`` stops at the first closing
brace, so it truncates every title that protects a capitalised term --
``{Highly accurate prediction with {AlphaFold}}`` -- and writing the truncated
value back out produces a ``.bib`` file with unbalanced braces that no BibTeX
engine will read. Capitalisation protection is routine in real bibliographies,
and ``extract_metadata.py`` emits it deliberately, so the naive form corrupts
this skill's own output.

Every producer in this skill renders through :func:`render_entry` and keys
through :func:`citation_key`, so entries from Crossref, PubMed, OpenAlex, and
Scholar are directly comparable and deduplication works across sources.
"""

from __future__ import annotations

import hashlib
import html
import os
import re
import stat
import sys
import tempfile
import unicodedata
from collections import OrderedDict
from pathlib import Path
from typing import Dict, List, Optional

# Field order used when rendering. Anything not listed keeps its input order
# and is appended after these.
FIELD_ORDER = [
    'author', 'editor', 'title', 'booktitle', 'journal',
    'year', 'month', 'volume', 'number', 'pages',
    'publisher', 'address', 'edition', 'series',
    'school', 'institution', 'organization',
    'howpublished', 'doi', 'url', 'isbn', 'issn',
    'note', 'abstract', 'keywords',
]

# @string, @comment and @preamble are not bibliography entries.
_NON_ENTRY_TYPES = {'string', 'comment', 'preamble'}

# What BibTeX reads as a field or macro name: no leading digit, any other
# character that is not a delimiter (`국문제목` is a name, `2nd-title` is not).
_NAME = r'(?![0-9])[^\s"#%\'(),={}]+'
_FIELD = re.compile(rf'\s*({_NAME})\s*=\s*(.*)$', re.DOTALL)
_PLAIN_NAME = re.compile(r'[A-Za-z][A-Za-z0-9_+:.-]*$')
_BARE_VALUE = re.compile(rf'[0-9]+(?=[\s#]|$)|{_NAME}')
STRING_DEFINITION = re.compile(rf'@\s*string\s*[{{(]\s*({_NAME})\s*=', re.IGNORECASE)


class BibTeXParseError(ValueError):
    """Raised when a BibTeX file contains an unterminated or malformed entry."""


def _is_outer_braced(value: str) -> bool:
    """True when the whole value is wrapped in one matched brace pair."""
    if not (value.startswith('{') and value.endswith('}')):
        return False
    depth = 0
    for index, char in enumerate(value):
        if char == '{':
            depth += 1
        elif char == '}':
            depth -= 1
            if depth == 0:
                # Only a wrapper if it closes at the very end; `{a} # {b}`
                # and `{a}{b}` must be left alone.
                return index == len(value) - 1
    return False


def _is_outer_quoted(value: str) -> bool:
    """True when the whole value is wrapped in one matched double-quote pair."""
    if len(value) < 2 or not (value.startswith('"') and value.endswith('"')):
        return False
    depth = 0
    for index in range(1, len(value)):
        char = value[index]
        if char == '{':
            depth += 1
        elif char == '}':
            depth = max(0, depth - 1)
        elif char == '"' and depth == 0:
            return index == len(value) - 1
    return False


def _unwrap_with_kind(value: str) -> tuple[str, bool]:
    """Return (unwrapped_value, is_expression) for a BibTeX field value.

    Values wrapped in outer braces or quotes are unwrapped as literal text.
    Bare macros (``jan``, ``jgr``), numbers, and ``#`` concatenations are kept
    as raw BibTeX expressions so rendering does not quote them into literals.
    """
    value = value.strip()
    if _is_outer_braced(value):
        return value[1:-1].strip(), False
    if _is_outer_quoted(value):
        return value[1:-1].strip(), False
    return value, True


def _unwrap(value: str) -> str:
    """Strip one layer of delimiters, preserving any nested braces inside."""
    return _unwrap_with_kind(value)[0]


def _read_value(text: str) -> tuple[List[str], int]:
    """The pieces of the leading ``piece # piece ...`` value and the index behind it, or -1 without one."""
    pieces: List[str] = []
    position = 0
    while True:
        while position < len(text) and text[position].isspace():
            position += 1
        start = position
        if text[position:position + 1] in ('{', '"'):
            closer = '}' if text[position] == '{' else '"'
            depth = 0
            for index in range(position + 1, len(text)):
                char = text[index]
                if char == closer and depth == 0:
                    break
                depth += (char == '{') - (char == '}')
                if depth < 0:
                    return pieces, -1
            else:
                return pieces, -1
            position = index + 1
        else:
            match = _BARE_VALUE.match(text, position)
            if not match:
                return pieces, -1
            position = match.end()
        pieces.append(text[start:position])
        rest = text[position:].lstrip()
        if not rest.startswith('#'):
            return pieces, len(text) - len(rest)
        position = len(text) - len(rest) + 1


def expand_value(text: str, macros: Dict[str, str]) -> Optional[str]:
    """What the leading ``piece # piece ...`` value of ``text`` stands for, or None without one.

    A macro that ``macros`` does not define, such as ``jan``, stays as ``\\0name\\0``.
    """
    pieces, end = _read_value(text)
    if end < 0:
        return None
    return ''.join(
        piece[1:-1] if piece[0] in '{"'
        else piece if piece.isdigit()
        else macros.get(piece.lower(), f'\0{piece.lower()}\0')
        for piece in pieces
    )


def _defined_macros(block: str, plain: bool, macros: Dict[str, str], number: int) -> Dict[str, str]:
    """``macros`` with what ``block`` defines.

    BibTeX reads an ``@string`` inside a comment and Biber does not: the value of
    one that is not ``plain`` is unknown and starts with ``\\0?``.
    """
    defined = {}
    for match in STRING_DEFINITION.finditer(block):
        rest = block[match.end():]
        value = expand_value(rest, macros) if plain else None
        if value is None or rest[_read_value(rest)[1]:] not in ('}', ')'):
            value = f'\0?{number}\0'
        defined[match.group(1).lower()] = value
    return {**macros, **defined} if defined else macros


def _field_problem(chunk: str) -> str:
    """Why BibTeX cannot read one ``name = value`` chunk; empty when it can."""
    match = _FIELD.match(chunk)
    if not match:
        return f'no field name in "{chunk.strip()[:40]}"'
    value = match.group(2)
    end = _read_value(value)[1]
    if end == len(value):
        return ''
    following = _FIELD.match(value[end:]) if end >= 0 else None
    if following:
        return f'missing comma before "{following.group(1)}"'
    return f'no valid value for "{match.group(1)}"'


def _split_top_level(body: str) -> List[str]:
    """Split on commas that sit outside braces and quotes."""
    parts: List[str] = []
    buffer: List[str] = []
    depth = 0
    in_quote = False

    for char in body:
        if char == '"' and depth == 0:
            in_quote = not in_quote
        elif char == '{':
            depth += 1
        elif char == '}':
            depth -= 1

        if char == ',' and depth == 0 and not in_quote:
            parts.append(''.join(buffer))
            buffer = []
        else:
            buffer.append(char)

    parts.append(''.join(buffer))
    return parts


def parse_bibtex_document(
    content: str, *, strict: bool = True, warnings: Optional[List[str]] = None,
) -> tuple[List[str], List[Dict]]:
    """Parse BibTeX source into ``(non_entry_blocks, entries)``.

    ``non_entry_blocks`` preserves ``@string``, ``@preamble``, ``@comment``
    and entries without a citation key verbatim in source order. Inter-entry
    text is attached to the following block as ``leading`` (or ``trailing``
    after the final entry) so formatting and sorting do not drop user notes.
    Each entry is ``{'type', 'key', 'fields', 'expr_fields', 'raw',
    'non_entries_before', 'macros'}`` plus, when needed, ``leading``, ``repeated`` (later
    values of a field BibTeX reads once) and ``verbatim`` (True when the entry
    must be written back from ``raw``: BibTeX would skip a part of it).
    ``macros`` maps the ``@string`` names defined before the entry to their text.
    What is kept unchanged is described in ``warnings`` when a list is given.
    When ``strict`` is True, an unterminated entry raises ``BibTeXParseError``.
    """
    non_entries: List[str] = []
    entries: List[Dict] = []
    macros: Dict[str, str] = {}
    length = len(content)
    position = 0
    chunk_start = 0
    line_no = 1
    counted = 0

    while True:
        at = content.find('@', position)
        if at < 0:
            break

        cursor = at + 1
        while cursor < length and content[cursor].isspace():
            cursor += 1
        type_start = cursor
        while cursor < length and not content[cursor].isspace() and content[cursor] not in '"{}()=,~#%\\':
            cursor += 1
        entry_type = content[type_start:cursor].lower()

        if not entry_type:
            position = at + 1
            continue

        while cursor < length and content[cursor].isspace():
            cursor += 1

        if cursor >= length or content[cursor] not in '{(':
            position = at + 1
            continue

        # Walk to the delimiter that matches the opener. A `)` inside braces or
        # quotes does not close an entry that was opened with `(`.
        in_parens = content[cursor] == '('
        depth = 0
        in_quote = False
        end = -1
        for scan in range(cursor + 1, length):
            char = content[scan]
            if depth == 0 and not in_quote and char == (')' if in_parens else '}'):
                end = scan
                break
            if char == '{':
                depth += 1
            elif char == '}':
                depth -= 1
            elif char == '"' and depth == 0 and in_parens and entry_type != 'comment':
                in_quote = not in_quote

        line_no += content.count('\n', counted, at)
        counted = at
        if end < 0:
            if strict:
                raise BibTeXParseError(
                    f'Unterminated @{entry_type} entry starting at line {line_no}'
                )
            break

        # Biber skips a line that starts with `%`, BibTeX does not. Keep the
        # `%` on the line of its entry, or the formatter would revive it.
        start = at
        line_start = max(chunk_start, content.rfind('\n', 0, at) + 1)
        commented = '%' in content[line_start:at]
        if commented:
            start = line_start

        leading = content[chunk_start:start].strip()
        raw = content[start:end + 1]
        position = end + 1
        chunk_start = position
        body = content[cursor + 1:end]
        chunks = _split_top_level(body)
        citation_key_text = chunks[0].strip()
        has_key = bool(citation_key_text) and '=' not in citation_key_text

        if entry_type in _NON_ENTRY_TYPES or not has_key:
            macros = _defined_macros(raw, entry_type == 'string' and not commented, macros, len(non_entries))
            non_entries.append(f'{leading}\n{raw}' if leading else raw)
            if entry_type not in _NON_ENTRY_TYPES and warnings is not None:
                warnings.append(f'line {line_no}: @{entry_type} has no citation key; kept unchanged')
            continue

        fields: "OrderedDict[str, str]" = OrderedDict()
        expr_fields: set[str] = set()
        repeated: List[str] = []
        latest: Dict[str, tuple[str, bool]] = {}
        problem = 'commented out with "%"' if commented else ''
        if '{' in citation_key_text or '}' in citation_key_text:
            problem = problem or 'braces in the citation key'
        for chunk in chunks[1:]:
            if not chunk.strip():
                continue
            problem = problem or _field_problem(chunk)
            match = _FIELD.match(chunk)
            if not match:
                continue
            field_name = match.group(1)
            if _PLAIN_NAME.match(field_name):
                field_name = field_name.lower()
            unwrapped, is_expr = _unwrap_with_kind(match.group(2))
            if field_name in fields:
                # BibTeX keeps the first value when a field is repeated, Biber the last.
                if (unwrapped, is_expr) != latest[field_name]:
                    repeated.append(chunk.strip())
                    latest[field_name] = (unwrapped, is_expr)
                continue
            latest[field_name] = (unwrapped, is_expr)
            fields[field_name] = unwrapped
            if is_expr:
                expr_fields.add(field_name)

        entry: Dict = {
            'type': entry_type,
            'key': citation_key_text,
            'fields': fields,
            'expr_fields': expr_fields,
            'raw': raw,
            'non_entries_before': len(non_entries),
            'macros': macros,
        }
        if leading:
            entry['leading'] = leading
        if repeated:
            entry['repeated'] = repeated
        if problem:
            entry['verbatim'] = True
        entries.append(entry)
        if warnings is not None:
            if problem:
                warnings.append(f'line {line_no}: {citation_key_text}: {problem}; entry kept unchanged')
            elif repeated:
                warnings.append(f'line {line_no}: {citation_key_text}: repeated field kept, BibTeX uses the first value')

    trailing = content[chunk_start:].strip()
    if trailing:
        if entries:
            entries[-1]['trailing'] = trailing
        else:
            non_entries.append(trailing)

    return non_entries, entries


def parse_bibtex(content: str) -> List[Dict]:
    """Parse BibTeX source into entry dictionaries.

    Each entry is ``{'type', 'key', 'fields', 'expr_fields', 'raw'}`` with
    ``fields`` an ``OrderedDict`` of lowercased field names to their unwrapped
    values. Malformed or unterminated entries stop the scan rather than raising.
    """
    _, entries = parse_bibtex_document(content, strict=False)
    return entries


def parse_bibtex_file(filepath: str) -> List[Dict]:
    """Parse a BibTeX file, reporting read errors rather than raising."""
    try:
        with open(filepath, 'r', encoding='utf-8') as handle:
            return parse_bibtex(handle.read())
    except OSError as error:
        print(f'Error reading file: {error}', file=sys.stderr)
        return []


def _append_problem(path: Path) -> str:
    """Why BibTeX cannot be appended to an existing file; empty when it can."""
    if not os.access(path, os.W_OK):
        return 'file is read-only'
    try:
        parse_bibtex_document(path.read_bytes().decode('utf-8'), strict=True)
    except UnicodeDecodeError:
        return 'not a UTF-8 file; refusing to append'
    except (OSError, BibTeXParseError) as error:
        return f'{error}; refusing to append'
    return ''


def check_output(output: str, *, append: bool = False) -> None:
    """Exit before any slow lookup when its result could not be saved.

    An existing file is never overwritten. With ``append`` it must be a
    complete UTF-8 BibTeX file.
    """
    path = Path(output)
    if append and path.is_file():
        problem = _append_problem(path)
    elif path.exists() or path.is_symlink():
        problem = 'output already exists; refusing to overwrite'
    elif not path.parent.is_dir() or not os.access(path.parent, os.W_OK):
        problem = 'output folder does not exist or is not writable'
    else:
        problem = ''
    if problem:
        sys.exit(f'Error: {output}: {problem}')


def _plain_title(title: str) -> str:
    """The letters and digits of a title, without markup, accents and case."""
    title = re.sub(r'</?[a-zA-Z][^<>]*>', '', html.unescape(title))
    # These commands are markup or accents; any other, as \alpha or \ss, stands for a character.
    title = re.sub(r'\\(?:text[a-z]+|[a-zA-Z]+\s*(?=\{[^}])|(?:it|em|bf|rm|sc|sl|[cvuHkrbdt])\s+(?=\w))', '', title)
    letters = str.maketrans({'ø': 'o', 'ł': 'l', 'æ': 'ae', 'œ': 'oe', 'ı': 'i'})
    return re.sub(r'[\W_]+', '', _ascii_fold(title).casefold().translate(letters))


def new_entries(entries: List[str], output: Optional[str] = None) -> List[str]:
    """The entries to write behind those in ``output``, each under a key that is free.

    BibTeX prints only the first of two entries with one key, ignoring case.
    So a work that the file or an earlier entry has is left out, and another
    work whose key is taken gets a letter (a..z, aa..).
    The keys to cite go to stderr.
    """
    # Not at the top: format_bibtex imports this module.
    from format_bibtex import _ENTRY_KEY, _LOOSE_FIELDS, _doi, _key_suffix, _keys_in_blocks, _same_work, _text

    def same(new: Dict, old: Optional[Dict]) -> bool:
        """True when it is certain that the key of ``old`` cites the work ``new``.

        With one DOI the titles decide, as databases word all else differently.
        Without one only a copy is certain: many reports have one title and year.
        """
        # BibTeX or Biber cannot read the entry, finds another one under its key, or prints none for it.
        if (old is None or old.get('verbatim') or taken[old['key'].lower()] is not old or old['type'] in ('xdata', 'set')
                or _text(new, 'chapter') != _text(old, 'chapter')):
            return False
        titles = [_plain_title(f'{_text(entry, "title")} {_text(entry, "subtitle")}') for entry in (new, old)]
        names = [{field for field, value in entry['fields'].items() if value} for entry in (new, old)]
        if _doi(new) and _doi(new) == _doi(old):
            if all(titles):
                return titles[0] == titles[1]
            # A title is missing, so what else both have must agree.
            compared, equal = (names[0] & names[1]) - _LOOSE_FIELDS - {'note'}, {'title': 'x', 'doi': _doi(new)}
        elif titles[0]:
            # An author's own remarks tell no works apart.
            compared, equal = (names[0] | names[1]) - {'abstract', 'annote', 'file', 'ids', 'keywords'}, {}
        else:
            return False
        return _same_work(*(
            dict(entry, expr_fields=entry['expr_fields'] - equal.keys(),
                 fields={**{field: value for field, value in entry['fields'].items() if field in compared}, **equal})
            for entry in (new, old)))

    path = Path(output) if output else None
    content = path.read_bytes().decode('utf-8', 'replace') if path and path.is_file() else ''
    non_entries, existing = parse_bibtex_document(content, strict=False)
    taken: Dict[str, Optional[Dict]] = {}
    by_doi: Dict[str, List[Dict]] = {}
    by_title: Dict[str, List[Dict]] = {}
    for entry in existing:
        for name in [entry['key'], *_text(entry, 'ids').split(',')]:
            taken.setdefault(name.strip().lower(), entry)
        if not entry.get('verbatim'):
            by_doi.setdefault(_doi(entry), []).append(entry)
            by_title.setdefault(_plain_title(_text(entry, 'title')), []).append(entry)
    for key in _keys_in_blocks(non_entries):
        taken.setdefault(key, None)
    # BibTeX reads an entry inside a comment too. It hides the ones behind it.
    for place, block in enumerate(non_entries):
        for key in map(str.lower, _ENTRY_KEY.findall(block)):
            old = taken.get(key)
            if old is None or old['key'].lower() != key or place < old['non_entries_before']:
                taken[key] = None

    added: List[str] = []
    for text in entries:
        parsed = parse_bibtex(text)
        if not parsed:
            added.append(text)
            continue
        entry, doi = parsed[0], _doi(parsed[0])
        base = key = entry['key']
        same_doi = by_doi.setdefault(doi, []) if doi else []
        same_title = by_title.setdefault(_plain_title(_text(entry, 'title')), [])
        found = next((other for other in same_doi or same_title if same(entry, other)), None)
        number = 0
        while not found and key.lower() in taken:
            if same(entry, taken[key.lower()]):
                found = taken[key.lower()]
            else:
                key = base + _key_suffix(number)
                number += 1
        title = _text(entry, 'title')
        if found:
            print(f'Cite {found["key"]} (already there, not added): {title}', file=sys.stderr)
            continue
        if key != base:
            print(f'Cite {key} ({base} is taken): {title}', file=sys.stderr)
        elif output:
            print(f'Cite {key}: {title}', file=sys.stderr)
        if same_doi:
            print(f'Shared DOI {doi}: {key} added beside {", ".join(other["key"] for other in same_doi)}; '
                  'check the DOI and the titles', file=sys.stderr)
        entry['key'] = key
        taken[key.lower()] = entry
        same_doi.append(entry)
        same_title.append(entry)
        added.append(text.replace(f'{{{base},', f'{{{key},', 1))
    return added


def write_output(output: str, text: str, *, append: bool = False) -> None:
    """Write a new file, or append BibTeX entries to an existing one."""
    check_output(output, append=append)
    path = Path(output)
    if append and not text.strip():
        return
    try:
        if append and path.is_file():
            existing = path.read_bytes()
            newline = b'\r\n' if b'\r\n' in existing else b'\n'
            if existing:
                existing += newline if existing.endswith(b'\n') else newline * 2
            replace_file(output, existing + text.encode('utf-8').replace(b'\n', newline))
            return
        handle = path.open('x', encoding='utf-8')
        try:
            with handle:
                handle.write(text)
        except BaseException:
            path.unlink()
            raise
    except OSError as error:
        sys.exit(f'Error writing output file: {error}')


def replace_file(filepath: str, data: bytes) -> None:
    """Replace a file's content in one step, so a failure leaves the old one.

    Follows a symbolic link to its target and keeps the file mode.
    """
    target = os.path.realpath(filepath)
    mode = stat.S_IMODE(os.stat(target).st_mode)
    if not os.access(target, os.W_OK):
        raise PermissionError(f'file is read-only: {filepath}')
    handle, temporary = tempfile.mkstemp(prefix='.bib-', suffix='.tmp', dir=os.path.dirname(target))
    try:
        with os.fdopen(handle, 'wb') as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(temporary, mode)
        os.replace(temporary, target)
    except BaseException:
        os.unlink(temporary)
        raise


def render_entry(
    entry_type: str,
    key: str,
    fields: Dict[str, str],
    expr_fields: Optional[set[str]] = None,
    preserve_empty: bool = False,
) -> str:
    """Render one entry with fields in a stable order and aligned values.

    Empty values are dropped unless ``preserve_empty`` is True, so metadata
    callers can pass dictionaries with unpopulated fields while the formatter
    can keep explicit empty fields (e.g. to suppress ``crossref`` inheritance).
    Fields named in ``expr_fields`` are emitted without outer braces
    (preserving bare macros and ``#`` concatenations).
    """
    present = OrderedDict()
    for name in FIELD_ORDER:
        if name in fields and (preserve_empty or fields[name]):
            present[name] = str(fields[name])
    for name, value in fields.items():
        if name not in present and (preserve_empty or value):
            present[name] = str(value)

    if not present:
        return f'@{entry_type}{{{key},\n}}'

    exprs = expr_fields or set()
    width = max(len(name) for name in present)
    lines = [f'@{entry_type}{{{key},']
    rendered = [
        f'  {name.ljust(width)} = {value}'
        if name in exprs
        else f'  {name.ljust(width)} = {{{value}}}'
        for name, value in present.items()
    ]
    lines.append(',\n'.join(rendered))
    lines.append('}')
    return '\n'.join(lines)


_PAGE_RANGE = re.compile(r'^(\d+)\s*(?:-{1,3}|–|—)\s*(\d+)$')


def format_pages(raw: Optional[str]) -> str:
    """Normalise a page field to a BibTeX en-dash range.

    Handles the two mistakes the previous per-script implementations made:
    a blanket ``replace('-', '--')`` turned an already-correct ``583--589``
    into ``583----589``, and PubMed's abbreviated ``MedlinePgn`` ranges
    (``1123-30``) need their end page expanded to ``1123--1130`` rather than
    being left as a nonsensical ``1123--30``. An end page that would not lie
    behind the start page (``134--1``) is left as the author wrote it.

    Values that are not ranges -- article numbers such as ``e0123456``,
    or discontinuous lists -- are returned unchanged.
    """
    if not raw:
        return ''

    pages = re.sub(r'^\s*pp?\.\s*', '', str(raw).strip(), flags=re.IGNORECASE)
    match = _PAGE_RANGE.match(pages)
    if not match:
        return pages

    start, end = match.group(1), match.group(2)
    if len(end) < len(start):
        completed = start[:len(start) - len(end)] + end
        if int(completed) > int(start):
            end = completed
    return f'{start}--{end}'


def _ascii_fold(text: str) -> str:
    """Reduce accented Latin characters to ASCII (Muller from Müller)."""
    decomposed = unicodedata.normalize('NFKD', text)
    return ''.join(char for char in decomposed if not unicodedata.combining(char))


def sanitize_key(text: str) -> str:
    """Reduce a string to characters that are safe in a BibTeX citation key.

    Keys reach both LaTeX and, in some workflows, the filesystem, and their
    source is a publisher-controlled metadata record. Restricting them to
    ASCII letters and digits keeps `O'Brien` and `Müller` from producing an
    entry that LaTeX rejects.
    """
    return re.sub(r'[^A-Za-z0-9]', '', _ascii_fold(text or ''))


def _looks_like_initials(word: str) -> bool:
    """True for `J`, `JA`, `J.A.` -- the initials half of a PubMed author."""
    stripped = word.replace('.', '')
    return bool(stripped) and len(stripped) <= 3 and stripped.isupper()


def citation_key(authors: str, year: str, title: str) -> str:
    """Build the citation key used by every producer in this skill.

    ``<FirstAuthorSurname><Year><FirstSubstantiveTitleWord>``, ASCII-folded and
    stripped of anything outside ``[A-Za-z0-9]``. Sharing one scheme across
    Crossref, PubMed, OpenAlex, and Scholar output is what makes the
    deduplication in ``format_bibtex.py`` and ``validate_citations.py`` able to
    see the same paper twice.
    """
    surname = ''
    if authors:
        first = authors.split(' and ')[0].strip()
        if ',' in first:
            surname = first.split(',')[0]
        else:
            words = first.split()
            if not words:
                surname = ''
            elif len(words) > 1 and _looks_like_initials(words[-1]):
                # PubMed's comma-less form puts the surname first: `Smith JA`.
                surname = words[0]
            else:
                # Western given-name-first order: `John Smith`.
                surname = words[-1]

    surname_ascii = sanitize_key(surname)
    surname = surname_ascii or 'unknown'

    digits = re.sub(r'[^0-9]', '', str(year or ''))
    year_part = digits[:4] if digits else 'XXXX'

    words = re.findall(r'[A-Za-z]{4,}', _ascii_fold(title or ''))
    keyword = words[0].lower() if words else 'paper'

    if (not surname_ascii and (authors or '').strip()) or (not words and (title or '').strip()):
        seed = (title or authors).strip() if not words else f'{(authors or "").strip()}\0{(title or "").strip()}'
        digest = hashlib.sha1(seed.encode('utf-8')).hexdigest()[:6]
        return f'{surname}{year_part}{keyword}{digest}'

    return f'{surname}{year_part}{keyword}'


_HTML_TAG_MAP = {
    'i': r'\emph',
    'em': r'\emph',
    'italic': r'\emph',
    'b': r'\textbf',
    'strong': r'\textbf',
    'bold': r'\textbf',
    'sup': r'\textsuperscript',
    'sub': r'\textsubscript',
    'scp': r'\textsc',
    'sc': r'\textsc',
}
_HTML_TAG_RE = re.compile(
    r'<(?:jats:)?(i|em|italic|b|strong|bold|sup|sub|scp|sc)\b[^>]*>(.*?)</(?:jats:)?\1>',
    re.IGNORECASE | re.DOTALL,
)
_TEX_SPECIAL_RE = re.compile(r'(?<!\\)([&%#_$])')


def _escape_plain_tex(text: str) -> str:
    decoded = html.unescape(text)
    parts = re.split(r'(\$[^$]+\$)', decoded)
    escaped = []
    for index, part in enumerate(parts):
        if index % 2 == 1:
            escaped.append(part)
        else:
            escaped.append(_TEX_SPECIAL_RE.sub(r'\\\1', part))
    return ''.join(escaped)


def escape_tex_text(text: Optional[str]) -> str:
    """Convert inline HTML formatting tags to TeX and escape TeX specials outside math."""
    if not text:
        return ''
    value = str(text)
    out: List[str] = []
    pos = 0
    for match in _HTML_TAG_RE.finditer(value):
        if match.start() > pos:
            out.append(_escape_plain_tex(value[pos:match.start()]))
        cmd = _HTML_TAG_MAP[match.group(1).lower()]
        inner = escape_tex_text(match.group(2))
        out.append(f'{cmd}{{{inner}}}')
        pos = match.end()
    if pos < len(value):
        out.append(_escape_plain_tex(value[pos:]))
    return ''.join(out)


# Terms whose capitalisation BibTeX would otherwise flatten in a title.
PROTECTED_TERMS = [
    'AlphaFold', 'CRISPR', 'COVID', 'SARS', 'DNA', 'RNA', 'mRNA', 'HIV',
    'AIDS', 'MRI', 'PCR', 'USA', 'UK', 'EU', 'GPU', 'CPU', 'AI', 'ML',
]


def protect_title(title: str) -> str:
    """Brace terms whose capitalisation must survive BibTeX style processing.

    Terms already inside braces are left alone, so running this twice is safe.
    """
    if not title:
        return ''

    for term in PROTECTED_TERMS:
        # Skip occurrences already wrapped, so the function is idempotent.
        title = re.sub(
            rf'(?<!\{{)\b{re.escape(term)}\b(?!\}})',
            f'{{{term}}}',
            title,
        )
    return title
