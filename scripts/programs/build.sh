#!/bin/sh
# Builds the programs of `cargo xtask programs`, static and for arm64 Linux, in a container of Alpine
# 3.20 that has this directory as /source and an empty one, for what it makes, as /made. The programs
# are C, as they are for testing the translator with what C compilers make of C libraries.
set -eu

fetch() { # URL SHA256: into the working directory, and nothing else runs before the checksum is right
  wget -q -O archive "$1"
  echo "$2  archive" | sha256sum -c -s
}

apk add -q busybox-static expat-dev expat-static gcc linux-headers lua5.4-dev make musl-dev python3 \
  tcl unzip xz xz-dev xz-static zlib-dev zlib-static
mkdir -p /made/bin /made/fuzz /made/python/lib /made/src /made/tcc/include
cp /source/src/* /made/src
cp /bin/busybox.static /made/bin/busybox

cd /source/src
flags="-static -Wall -Werror"
gcc $flags -O2 hello.c -o /made/bin/hello
gcc $flags -O2 libc.c -o /made/bin/libc -lm
gcc $flags -O0 libc.c -o /made/bin/libc-O0 -lm
gcc $flags -O2 -I/usr/include/lua5.4 lua.c -o /made/bin/lua /usr/lib/lua5.4/liblua.a -lm

# SQLite, with its two test programs that need neither Tcl nor a file system to write to.
mkdir -p /build/sqlite && cd /build/sqlite
fetch https://www.sqlite.org/2024/sqlite-src-3450300.zip \
  ec0c959e42cb5f1804135d0555f8ea32be6ff2048eb181bccd367c8f53f185d1
unzip -q archive && cd sqlite-src-*
./configure --disable-shared --disable-tcl > log 2>&1
make sqlite3.c fuzzcheck LTLINK_EXTRAS=-all-static >> log 2>&1
options="-DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_ENABLE_RTREE
  -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_THREADSAFE=0"
gcc -O2 $options -c sqlite3.c -o sqlite3.o
gcc -O2 -static -I. /source/src/sql.c sqlite3.o -o /made/bin/sql -lm
gcc -O2 -static -I. $options test/speedtest1.c sqlite3.o -o /made/bin/speedtest1 -lm
cp fuzzcheck /made/bin
cp test/fuzzdata*.db /made/fuzz
cp sqlite3.c sqlite3.h /made/src

# A small C compiler, and what it takes to make a program with it.
mkdir -p /build/tcc && cd /build/tcc
fetch https://download.savannah.gnu.org/releases/tinycc/tcc-0.9.27.tar.bz2 \
  de23af78fca90ce32dff2dd45b3432b2334740bb9bb7b05bf60fdbfc396ceb9c
tar xf archive && cd tcc-*
./configure --config-musl --extra-cflags="-O2 -static" --extra-ldflags=-static > log 2>&1
make tcc libtcc1.a >> log 2>&1
cp tcc /made/bin
cp include/*.h /made/tcc/include
cp libtcc1.a /made/tcc
cd /usr/include && cp -r *.h bits sys /made/tcc/include

# Python, with the modules of its library that are C built in, and the others in one archive.
mkdir -p /build/python && cd /build/python
fetch https://www.python.org/ftp/python/3.12.8/Python-3.12.8.tar.xz \
  c909157bb25ec114e5869124cc2a9c4a4d4c1e957ca4ff553f1edc692101154e
tar xf archive && cd Python-*
./configure --disable-shared --disable-test-modules --without-ensurepip LDFLAGS=-static \
  LINKFORSHARED=" " MODULE_BUILDTYPE=static py_cv_module__ctypes=n/a > log 2>&1
make -j"$(nproc)" LDFLAGS=-static LINKFORSHARED=" " python >> log 2>&1
cp python /made/bin
cd Lib && python3 - << 'PYTHON'
import os, zipfile

with zipfile.ZipFile("/made/python/lib/python312.zip", "w", zipfile.ZIP_DEFLATED) as archive:
    for directory, inner, files in os.walk("."):
        inner[:] = sorted(set(inner) - {"__pycache__", "ensurepip", "idlelib", "lib2to3", "tkinter", "turtledemo"})
        for file in sorted(files):
            if file.endswith(".py"):
                archive.write(os.path.join(directory, file))
PYTHON
