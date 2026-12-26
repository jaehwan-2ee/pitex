/* Embedding header that upstream synctex_parser.c includes when
 * SYNCTEX_USE_LOCAL_HEADER is defined (see its "local header" note).
 * HAVE_SETLOCALE is deliberately left undefined: upstream would switch the
 * process-wide LC_NUMERIC around strtod, racing the app's other threads.
 * pitex_synctex.c pins a thread-local "C" locale around every call instead. */
#ifndef PITEX_SYNCTEX_PARSER_LOCAL_H
#define PITEX_SYNCTEX_PARSER_LOCAL_H

#define HAVE_LOCALE_H 1
#if defined(_MSC_VER)
#define SYNCTEX_INLINE __inline
#else
#define SYNCTEX_INLINE inline
#endif

#include <stddef.h>
/* Every node the parser allocates is charged to the shim's per-call budget,
 * so a corrupt file whose form refs expand without end fails instead of
 * growing until the process is killed. */
void *pitex_synctex_malloc(size_t size);
#define _synctex_malloc pitex_synctex_malloc
/* Upstream reports each refused allocation; once the budget is spent those
 * reports would flood stderr, so the shim drops them. */
int pitex_synctex_error(const char *reason, ...);
#define _synctex_error pitex_synctex_error

#include <zlib.h>
/* Bound decompressed bytes read during a parse so a small crafted .synctex.gz
 * bomb (e.g. megabytes of trailing newlines) fails fast instead of spinning. */
int pitex_synctex_gzread(gzFile file, void *buf, unsigned len);
#define gzread pitex_synctex_gzread
#if defined(_WIN32)
/* gzopen takes ANSI paths on Windows; pitex passes UTF-8. */
gzFile pitex_synctex_gzopen_utf8(const char *path, const char *mode);
#define gzopen pitex_synctex_gzopen_utf8
#endif

#endif
