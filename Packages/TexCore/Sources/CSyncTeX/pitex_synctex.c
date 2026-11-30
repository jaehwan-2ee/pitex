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
#if defined(_WIN32)
#include <windows.h>
#include <zlib.h>
#else
#include <pthread.h>
#if defined(__APPLE__)
#include <xlocale.h>
#endif
#endif

struct pitex_synctex {
    synctex_scanner_p scanner;
};

/* The CLI runs in the "C" locale; switch only this thread so strtod while
 * parsing and %f while printing match it without touching other threads. */
#if defined(_WIN32)
typedef struct {
    int previous_mode;
    char *previous_locale;
} c_locale_scope;

static c_locale_scope enter_c_locale(void)
{
    c_locale_scope scope;
    const char *current;
    scope.previous_mode = _configthreadlocale(_ENABLE_PER_THREAD_LOCALE);
    current = setlocale(LC_ALL, NULL);
    scope.previous_locale = current ? _strdup(current) : NULL;
    setlocale(LC_ALL, "C");
    return scope;
}

static void leave_c_locale(c_locale_scope scope)
{
    if (scope.previous_locale) {
        setlocale(LC_ALL, scope.previous_locale);
        free(scope.previous_locale);
    }
    _configthreadlocale(scope.previous_mode);
}

gzFile pitex_synctex_gzopen_utf8(const char *path, const char *mode)
{
    gzFile file = NULL;
    int length = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, NULL, 0);
    wchar_t *wide;
    if (length <= 0 || NULL == (wide = malloc(sizeof(wchar_t) * (size_t)length))) {
        return NULL;
    }
    if (MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, -1, wide, length) == length) {
        file = gzopen_w(wide, mode);
    }
    free(wide);
    return file;
}
#else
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
    if (buffer->failed) {
        free(buffer->bytes);
        return NULL;
    }
    if (NULL == buffer->bytes) {
        return calloc(1, 1);
    }
    return buffer->bytes;
}

pitex_synctex *pitex_synctex_open(const char *output)
{
    pitex_synctex *handle;
    c_locale_scope scope;
    if (NULL == output || NULL == (handle = calloc(1, sizeof *handle))) {
        return NULL;
    }
    scope = enter_c_locale();
    handle->scanner = synctex_scanner_new_with_output_file(output, NULL, 1);
    leave_c_locale(scope);
    if (NULL == handle->scanner) {
        free(handle);
        return NULL;
    }
    return handle;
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

void pitex_synctex_free_text(char *text)
{
    free(text);
}
