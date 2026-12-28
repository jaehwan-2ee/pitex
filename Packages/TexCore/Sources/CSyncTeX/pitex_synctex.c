#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE
#endif
#include "pitex_synctex.h"
#include "synctex_parser.h"
#include <locale.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <zlib.h>
#if defined(_WIN32)
#include <windows.h>
#else
#include <pthread.h>
#if defined(__APPLE__)
#include <xlocale.h>
#endif
#endif

struct pitex_synctex {
    synctex_scanner_p scanner;
    size_t parse_bytes; /* node bytes the parse used; bounds each query too */
};

/* Node bytes allowed: a parse gets the base plus 16 per byte of .synctex text
 * (real engine output needs 3 to 4.3), a query the base plus what the parse
 * used (a query's 48-byte handles never outnumber the 72+-byte nodes they
 * point to). Only a runaway (cyclic form refs in a corrupt file) reaches
 * them, or valid metadata too dense for BUDGET_MAX. */
#define BUDGET_BASE ((size_t)16 << 20)
#define BUDGET_PER_BYTE 16
/* Hard ceiling on the per-call node allocation budget and estimated .synctex
 * text size so neither an oversized plain file nor a crafted gzip ISIZE
 * trailer (e.g. 4 GiB or a small gzip of trailing newlines) can defeat the
 * runaway memory bound. Repetitive TeX tables can compress ~80x+, so capping
 * ISIZE at 128x the compressed file size (matching READ_BUDGET_GZIP_RATIO)
 * preserves legitimate repetitive documents while BUDGET_MAX keeps the hard
 * memory ceiling intact.
 * Measured: pdfTeX's dense math needs 138 MB of nodes at 579 pages and 197 MB
 * at 826; a cyclic file that spends all of BUDGET_MAX peaks at 224 MiB RSS,
 * below the 256 MiB the tests allow. */
#define BUDGET_MAX ((size_t)192 << 20)
#define SYNCTEX_TEXT_SIZE_MAX ((BUDGET_MAX - BUDGET_BASE) / BUDGET_PER_BYTE)
#define SYNCTEX_GZIP_MAX_RATIO 128
#define READ_BUDGET_BASE ((size_t)1 << 20)
#define READ_BUDGET_MAX ((size_t)64 << 20)
#define READ_BUDGET_GZIP_RATIO 128

void *_synctex_malloc(size_t size);
static _Thread_local size_t budget_left;
static _Thread_local size_t read_budget_left;
static _Thread_local int budget_spent;

void *pitex_synctex_malloc(size_t size)
{
    if (size > budget_left) {
        budget_spent = 1;
        return NULL;
    }
    budget_left -= size;
    return _synctex_malloc(size);
}

int pitex_synctex_gzread(gzFile file, void *buf, unsigned len)
{
    if (len == 0) {
        return 0;
    }
    if (read_budget_left == 0) {
        unsigned char extra;
        int probe = gzread(file, &extra, 1);
        if (probe > 0) {
            budget_spent = 1;
            budget_left = 0;
            return -1;
        }
        return probe;
    }
    unsigned want = (size_t)len > read_budget_left ? (unsigned)read_budget_left : len;
    int got = gzread(file, buf, want);
    if (got > 0) {
        read_budget_left -= (size_t)got;
    }
    return got;
}

int pitex_synctex_error(const char *reason, ...)
{
    va_list arguments;
    int written;
    if (budget_spent) {
        return 0;
    }
    va_start(arguments, reason);
    written = fprintf(stderr, "! SyncTeX Error : ") + vfprintf(stderr, reason, arguments) + fprintf(stderr, "\n");
    va_end(arguments);
    return written;
}

static void start_budget(size_t bytes, size_t read_bytes)
{
    budget_left = bytes;
    read_budget_left = read_bytes;
    budget_spent = 0;
}

/* The CLI runs in the "C" locale; switch only this thread so strtod while
 * parsing and %f while printing match it without touching other threads. */
#if defined(_WIN32)
typedef struct {
    int active;
    int previous_mode;
    char *previous_locale;
} c_locale_scope;

static c_locale_scope enter_c_locale(void)
{
    c_locale_scope scope = {0, -1, NULL};
    int previous_mode = _configthreadlocale(_ENABLE_PER_THREAD_LOCALE);
    const char *current;
    char *saved;
    if (previous_mode == -1) {
        return scope;
    }
    current = setlocale(LC_ALL, NULL);
    saved = current ? _strdup(current) : NULL;
    if (!saved) {
        if (previous_mode != _ENABLE_PER_THREAD_LOCALE) {
            _configthreadlocale(previous_mode);
        }
        return scope;
    }
    scope.active = 1;
    scope.previous_mode = previous_mode;
    scope.previous_locale = saved;
    setlocale(LC_ALL, "C");
    return scope;
}

static void leave_c_locale(c_locale_scope scope)
{
    if (!scope.active) {
        return;
    }
    if (scope.previous_locale) {
        setlocale(LC_ALL, scope.previous_locale);
        free(scope.previous_locale);
    }
    if (scope.previous_mode != _ENABLE_PER_THREAD_LOCALE) {
        _configthreadlocale(scope.previous_mode);
    }
}

static wchar_t *wide_path(const char *path)
{
    int length = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, NULL, 0);
    wchar_t *wide;
    if (length <= 0 || NULL == (wide = malloc(sizeof(wchar_t) * (size_t)length))) {
        return NULL;
    }
    if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, wide, length) != length) {
        free(wide);
        return NULL;
    }
    return wide;
}

gzFile pitex_synctex_gzopen_utf8(const char *path, const char *mode)
{
    wchar_t *wide = wide_path(path);
    gzFile file = wide ? gzopen_w(wide, mode) : NULL;
    free(wide);
    return file;
}

static FILE *open_read(const char *path)
{
    wchar_t *wide = wide_path(path);
    FILE *file = wide ? _wfopen(wide, L"rb") : NULL;
    free(wide);
    return file;
}
#else
static FILE *open_read(const char *path)
{
    return fopen(path, "rb");
}

typedef locale_t c_locale_scope;
static locale_t c_locale = (locale_t)0;
static pthread_once_t c_locale_once = PTHREAD_ONCE_INIT;

static void make_c_locale(void)
{
    c_locale = newlocale(LC_ALL_MASK, "C", (locale_t)0);
}

static c_locale_scope enter_c_locale(void)
{
    pthread_once(&c_locale_once, make_c_locale);
    return c_locale ? uselocale(c_locale) : (locale_t)0;
}

static void leave_c_locale(c_locale_scope previous)
{
    if (previous) {
        uselocale(previous);
    }
}
#endif

typedef struct {
    char *bytes;
    size_t length;
    size_t capacity;
    int failed;
} text_buffer;

static void append(text_buffer *buffer, const char *format, ...)
{
    va_list arguments;
    int needed;
    if (buffer->failed) {
        return;
    }
    va_start(arguments, format);
    needed = vsnprintf(NULL, 0, format, arguments);
    va_end(arguments);
    if (needed < 0) {
        buffer->failed = 1;
        return;
    }
    if (buffer->length + (size_t)needed + 1 > buffer->capacity) {
        size_t capacity = (buffer->capacity ? buffer->capacity : 256);
        char *grown;
        while (capacity < buffer->length + (size_t)needed + 1) {
            capacity *= 2;
        }
        if (NULL == (grown = realloc(buffer->bytes, capacity))) {
            buffer->failed = 1;
            return;
        }
        buffer->bytes = grown;
        buffer->capacity = capacity;
    }
    va_start(arguments, format);
    vsnprintf(buffer->bytes + buffer->length, buffer->capacity - buffer->length, format, arguments);
    va_end(arguments);
    buffer->length += (size_t)needed;
}

static char *finish(text_buffer *buffer)
{
    if (budget_spent) { /* a runaway query answers nothing */
        free(buffer->bytes);
        return calloc(1, 1);
    }
    if (buffer->failed) {
        free(buffer->bytes);
        return NULL;
    }
    if (NULL == buffer->bytes) {
        return calloc(1, 1);
    }
    return buffer->bytes;
}

/* Estimates the .synctex text size and decompressed read cap for `output`:
 * upstream tries "<base>.synctex" first, then "<base>.synctex.gz". */
static size_t synctex_text_size(const char *output, size_t *read_cap)
{
    size_t length = strlen(output), base = length, size = 0;
    char *name = malloc(length + sizeof ".synctex.gz");
    FILE *file;
    *read_cap = READ_BUDGET_MAX;
    if (NULL == name) {
        return 0;
    }
    while (base > 0 && output[base - 1] != '.' && output[base - 1] != '/' && output[base - 1] != '\\') {
        --base;
    }
    base = (base > 0 && output[base - 1] == '.') ? base - 1 : length;
    memcpy(name, output, base);
    strcpy(name + base, ".synctex");
    if (NULL == (file = open_read(name))) {
        strcpy(name + base, ".synctex.gz");
        if (NULL != (file = open_read(name))) {
            if (0 == fseek(file, 0, SEEK_END)) {
                long end = ftell(file);
                if (end >= 4) {
                    size_t gz_size = (size_t)end;
                    size_t gz_bound = gz_size <= SYNCTEX_TEXT_SIZE_MAX / SYNCTEX_GZIP_MAX_RATIO
                        ? gz_size * SYNCTEX_GZIP_MAX_RATIO
                        : SYNCTEX_TEXT_SIZE_MAX;
                    size_t gz_read_bound = gz_size <= READ_BUDGET_MAX / READ_BUDGET_GZIP_RATIO
                        ? gz_size * READ_BUDGET_GZIP_RATIO
                        : READ_BUDGET_MAX;
                    *read_cap = gz_read_bound > READ_BUDGET_BASE ? gz_read_bound : READ_BUDGET_BASE;
                    unsigned char trailer[4];
                    if (0 == fseek(file, -4, SEEK_END) && 4 == fread(trailer, 1, 4, file)) {
                        size = (size_t)trailer[0] | (size_t)trailer[1] << 8 | (size_t)trailer[2] << 16 | (size_t)trailer[3] << 24;
                        if (size > gz_bound) {
                            size = gz_bound;
                        }
                    }
                }
            }
        }
    } else if (0 == fseek(file, 0, SEEK_END)) {
        long end = ftell(file);
        size = end > 0 ? (size_t)end : 0;
    }
    if (size > SYNCTEX_TEXT_SIZE_MAX) {
        size = SYNCTEX_TEXT_SIZE_MAX;
    }
    if (file) {
        fclose(file);
    }
    free(name);
    return size;
}

pitex_synctex *pitex_synctex_open_status(const char *output, int *out_status)
{
    pitex_synctex *handle;
    c_locale_scope scope;
    if (out_status) {
        *out_status = PITEX_SYNCTEX_OPEN_FAILED;
    }
    if (NULL == output || NULL == (handle = calloc(1, sizeof *handle))) {
        return NULL;
    }
    scope = enter_c_locale();
    size_t read_cap = READ_BUDGET_MAX;
    size_t text_size = synctex_text_size(output, &read_cap);
    size_t budget = text_size <= (BUDGET_MAX - BUDGET_BASE) / BUDGET_PER_BYTE
        ? BUDGET_BASE + BUDGET_PER_BYTE * text_size
        : BUDGET_MAX;
    start_budget(budget, read_cap);
    handle->scanner = synctex_scanner_new_with_output_file(output, NULL, 1);
    handle->parse_bytes = budget - budget_left;
    leave_c_locale(scope);
    if (budget_spent) {
        if (handle->scanner) {
            synctex_scanner_free(handle->scanner);
            handle->scanner = NULL;
        }
        if (out_status) {
            *out_status = PITEX_SYNCTEX_OPEN_BUDGET_EXCEEDED;
        }
        free(handle);
        return NULL;
    }
    if (NULL == handle->scanner) {
        free(handle);
        return NULL;
    }
    if (out_status) {
        *out_status = PITEX_SYNCTEX_OPEN_OK;
    }
    return handle;
}

pitex_synctex *pitex_synctex_open(const char *output)
{
    return pitex_synctex_open_status(output, NULL);
}

void pitex_synctex_close(pitex_synctex *handle)
{
    if (handle) {
        synctex_scanner_free(handle->scanner);
        free(handle);
    }
}

/* Mirrors synctex_main.c's synctex_view_proceed result printing. */
char *pitex_synctex_view(pitex_synctex *handle, const char *input, int line, int column, const char *output_label)
{
    text_buffer buffer = {NULL, 0, 0, 0};
    synctex_node_p node;
    c_locale_scope scope = enter_c_locale();
    start_budget(BUDGET_BASE + handle->parse_bytes, READ_BUDGET_MAX);
    if (synctex_display_query(handle->scanner, input, line, column, 0) > 0 && (node = synctex_scanner_next_result(handle->scanner)) != NULL) {
        append(&buffer, "SyncTeX result begin\n");
        do {
            append(&buffer,
                   "Output:%s\nPage:%i\nx:%f\ny:%f\nh:%f\nv:%f\nW:%f\nH:%f\nbefore:%s\noffset:%i\nmiddle:%s\nafter:%s\n",
                   output_label,
                   synctex_node_page(node),
                   synctex_node_visible_h(node),
                   synctex_node_visible_v(node),
                   synctex_node_box_visible_h(node),
                   synctex_node_box_visible_v(node) + synctex_node_box_visible_depth(node),
                   synctex_node_box_visible_width(node),
                   synctex_node_box_visible_height(node) + synctex_node_box_visible_depth(node),
                   "",
                   -1,
                   "",
                   "");
        } while ((node = synctex_scanner_next_result(handle->scanner)) != NULL);
        append(&buffer, "SyncTeX result end\n");
    }
    leave_c_locale(scope);
    return finish(&buffer);
}

/* Mirrors synctex_main.c's synctex_edit_proceed result printing, including
 * its quirk of naming the first result's input on every record. */
char *pitex_synctex_edit(pitex_synctex *handle, int page, double x, double y, const char *output_label)
{
    text_buffer buffer = {NULL, 0, 0, 0};
    synctex_node_p node;
    const char *input;
    c_locale_scope scope = enter_c_locale();
    start_budget(BUDGET_BASE + handle->parse_bytes, READ_BUDGET_MAX);
    if (synctex_edit_query(handle->scanner, page, (float)x, (float)y) > 0 && (node = synctex_scanner_next_result(handle->scanner)) != NULL &&
        (input = synctex_scanner_get_name(handle->scanner, synctex_node_tag(node))) != NULL) {
        append(&buffer, "SyncTeX result begin\n");
        do {
            append(&buffer,
                   "Output:%s\nInput:%s\nLine:%i\nColumn:%i\nOffset:%i\nContext:%s\n",
                   output_label,
                   input,
                   synctex_node_line(node),
                   synctex_node_column(node),
                   0,
                   "");
        } while ((node = synctex_scanner_next_result(handle->scanner)) != NULL);
        append(&buffer, "SyncTeX result end\n");
    }
    leave_c_locale(scope);
    return finish(&buffer);
}

char *pitex_synctex_inputs(pitex_synctex *handle)
{
    text_buffer buffer = {NULL, 0, 0, 0};
    synctex_node_p input;
    const char *name;
    start_budget(BUDGET_BASE + handle->parse_bytes, READ_BUDGET_MAX); /* clears a stale budget_spent that finish() reads */
    for (input = synctex_scanner_input(handle->scanner); input; input = synctex_node_sibling(input)) {
        if ((name = synctex_node_get_name(input)) != NULL) {
            append(&buffer, "Input:%i:%s\n", synctex_node_tag(input), name);
        }
    }
    return finish(&buffer);
}

void pitex_synctex_free_text(char *text)
{
    free(text);
}

int pitex_synctex_gunzip(const char *path, size_t max_bytes, char **out_bytes, size_t *out_len)
{
    gzFile file;
    char *buffer = NULL;
    size_t length = 0;
    size_t capacity = 0;
    const size_t chunk = 65536;

    if (out_bytes == NULL || out_len == NULL || path == NULL) {
        return PITEX_GUNZIP_OPEN_FAILED;
    }
    *out_bytes = NULL;
    *out_len = 0;

#if defined(_WIN32)
    file = pitex_synctex_gzopen_utf8(path, "rb");
#else
    file = gzopen(path, "rb");
#endif
    if (file == NULL) {
        return PITEX_GUNZIP_OPEN_FAILED;
    }
    /* zlib reads plain files transparently (`gzdirect == 1`). Reject them to
     * match `/usr/bin/gzip -dc`. */
    if (gzdirect(file) != 0) {
        gzclose(file);
        return PITEX_GUNZIP_NOT_GZIP;
    }

    for (;;) {
        size_t want = chunk;
        int got;
        if (max_bytes > 0) {
            if (length >= max_bytes) {
                break;
            }
            if (want > max_bytes - length) {
                want = max_bytes - length;
            }
        }
        if (length + want > capacity) {
            size_t next_cap = capacity ? capacity * 2 : chunk;
            char *grown;
            while (next_cap < length + want) {
                if (next_cap > ((size_t)-1) / 2) {
                    free(buffer);
                    gzclose(file);
                    return PITEX_GUNZIP_OOM;
                }
                next_cap *= 2;
            }
            if (max_bytes > 0 && next_cap > max_bytes) {
                next_cap = max_bytes;
            }
            grown = realloc(buffer, next_cap);
            if (grown == NULL) {
                free(buffer);
                gzclose(file);
                return PITEX_GUNZIP_OOM;
            }
            buffer = grown;
            capacity = next_cap;
        }
        got = gzread(file, buffer + length, (unsigned int)want);
        if (got < 0) {
            free(buffer);
            gzclose(file);
            return PITEX_GUNZIP_CORRUPT;
        }
        if (got == 0) {
            int errnum = Z_OK;
            (void)gzerror(file, &errnum);
            if ((errnum != Z_OK && errnum != Z_STREAM_END) || gzeof(file) == 0) {
                free(buffer);
                gzclose(file);
                return PITEX_GUNZIP_CORRUPT;
            }
            break;
        }
        length += (size_t)got;
    }

    if (gzclose(file) != Z_OK) {
        free(buffer);
        return PITEX_GUNZIP_CORRUPT;
    }
    *out_bytes = buffer;
    *out_len = length;
    return PITEX_GUNZIP_OK;
}
