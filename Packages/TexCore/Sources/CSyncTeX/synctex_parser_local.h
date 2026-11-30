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

#include <zlib.h>
#if defined(_WIN32)
/* gzopen takes ANSI paths on Windows; pitex passes UTF-8. */
gzFile pitex_synctex_gzopen_utf8(const char *path, const char *mode);
#define gzopen pitex_synctex_gzopen_utf8
#endif

#endif
