#!/bin/sh
# Builds older gits for the end-to-end tests, which take them as RIFT_OLD_GITS:
#
#     tests/oldgit.sh [VERSION...]
#     RIFT_OLD_GITS=... python3 tests/e2e.py
#
# The default versions are the oldest git rift works with (2.17.0, 2.17.6),
# the ones on each side of a way older gits answer differently (2.18.5 and
# 2.20.5: a file added with -N; 2.20.5 and 2.25.1: --show-toplevel without a
# work tree; 2.30.9 and 2.31.8: --path-format; 2.35.8: core.fsmonitor as a
# hook; 2.39.5 and 2.45.4: GIT_INTERNAL_SUPER_PREFIX, a .git folder called a
# bare repository, a time in UTC), the gits Ubuntu 20.04 and Debian 11 ship
# (2.25.1, 2.30.2), Ubuntu 22.04's line (2.34.8), Debian 12's git (2.39.5),
# and gits rift refuses (2.11.4, 2.15.4, 2.16.2). Each is built once, from
# its release on kernel.org, into
# ${RIFT_OLD_GIT_DIR:-~/.cache/rift-old-gits}/VERSION/bin/git, without what
# the tests don't use (translations, https, Perl, Python, Tcl). It needs
# make, a C compiler and zlib. The last line printed is the RIFT_OLD_GITS to
# use.
set -eu
dir=${RIFT_OLD_GIT_DIR:-$HOME/.cache/rift-old-gits}
versions=${*:-2.11.4 2.15.4 2.16.2 2.17.0 2.17.6 2.18.5 2.20.5 2.25.1 2.30.2 2.30.9 2.31.8 2.34.8 2.35.8 2.39.5 2.45.4}
jobs=$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)
mkdir -p "$dir/src"
gits=""
for v in $versions; do
  if [ ! -x "$dir/$v/bin/git" ]; then
    tarball="$dir/src/git-$v.tar.xz"
    [ -f "$tarball" ] || curl -fsSL -o "$tarball" "https://mirrors.edge.kernel.org/pub/software/scm/git/git-$v.tar.xz"
    rm -rf "$dir/src/git-$v"
    tar -xf "$tarball" -C "$dir/src"
    echo "building git $v" >&2
    # Old code meets new compilers: their newer errors are only warnings here.
    if ! make -C "$dir/src/git-$v" -j"$jobs" prefix="$dir/$v" \
        NO_GETTEXT=1 NO_TCLTK=1 NO_PERL=1 NO_PYTHON=1 NO_CURL=1 NO_EXPAT=1 NO_OPENSSL=1 NO_INSTALL_HARDLINKS=1 \
        CFLAGS="-O2 -std=gnu99 -Wno-error -Wno-implicit-function-declaration -Wno-deprecated-declarations -Wno-int-conversion" \
        install > "$dir/src/build-$v.log" 2>&1; then
      echo "git $v didn't build: $dir/src/build-$v.log" >&2
      exit 1
    fi
  fi
  gits="$gits${gits:+:}$dir/$v/bin/git"
done
echo "RIFT_OLD_GITS=$gits"
