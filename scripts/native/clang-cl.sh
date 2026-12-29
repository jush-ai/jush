#!/usr/bin/env bash
# cc-rs passes one source file last, after the option terminator.
case "${CARGO_PKG_NAME:-}:${CARGO_CFG_TARGET_ARCH:-}:${!#}" in
  libwebp-sys2:x86_64:*_sse41.c)
    # WebP dispatches to these files after a CPU check. Enabling SSE4.1
    # for the whole library would defeat that check on older CPUs.
    set -- -msse4.1 "$@"
    ;;
  psm:aarch64:*/aarch_aapcs64.s)
    # psm skips preprocessing for MSVC, but its GNU assembly needs the
    # Windows macros. Older clang-cl accepts -x only through /clang:, which
    # appends its arguments, so pass the source with it to keep -x first.
    set -- -DCFG_TARGET_OS_windows /clang:-xassembler-with-cpp \
      "/clang:${!#}" "${@:1:$#-1}"
    ;;
esac
exec clang-cl "$@"
