#!/bin/sh
# Builds the programs of `cargo xtask programs`, static and for the CPU it runs on, in a container of
# Alpine 3.20 that has this directory as /source and the one for what it makes as /made. With the argument
# `signed` they are for ARMv8.4 with signed returns, and nothing but the programs goes there. Both CPUs' ones
# come from the same sources, compiler and flags, so that their speed can be compared. The programs are
# C, as they are for testing the translator with what C compilers make of C libraries, and one is C++, whose
# exceptions read return addresses from the stack.
set -eu
made=/made
bin=$made/$(uname -m)
if [ "${1:-}" = signed ]; then
  made=/build/made
  bin=$made/signed
  mkdir -p /build/first
  for cc in gcc g++; do
    printf '#!/bin/sh\nexec /usr/bin/%s "$@" -march=armv8.4-a -mbranch-protection=standard\n' $cc > /build/first/$cc
    chmod +x /build/first/$cc
  done
  PATH=/build/first:$PATH
fi

fetch() { # URL SHA256: into the working directory, and nothing else runs before the checksum is right
  wget -q -O archive "$1"
  echo "$2  archive" | sha256sum -c -s
}

apk add -q expat-dev expat-static g++ gcc linux-headers lua5.4-dev make musl-dev \
  openssl-dev openssl-libs-static perl python3 \
  tcl unzip xz xz-dev xz-static zlib-dev zlib-static
mkdir -p "$bin" $made/fuzz $made/python/lib $made/src
cp /source/src/* $made/src

cd /source/src
flags="-static -Wall -Werror"
gcc $flags -O2 hello.c -o $bin/hello
gcc $flags -O2 libc.c -o $bin/libc -lm
gcc $flags -O0 libc.c -o $bin/libc-O0 -lm
gcc $flags -O2 -I/usr/include/lua5.4 lua.c -o $bin/lua /usr/lib/lua5.4/liblua.a -lm
gcc $flags -O2 digest.c -o $bin/digest -lcrypto
g++ $flags -O2 -std=c++20 throws.cc -o $bin/throws
# Loops of vectors, as apps are built: for ARM with the dot products that every CPU of an ARM Mac has, for x86-64 with what any has.
[ "$(uname -m)" = aarch64 ] && cpu=armv8.2-a+dotprod || cpu=x86-64
gcc $flags -O3 -std=gnu17 -ffp-contract=off -fno-math-errno -march=$cpu kernels.c -o $bin/kernels

# busybox, with its symbols. It would use SHA instructions of x86-64 but not ARM's; `digest` uses both.
mkdir -p /build/busybox && cd /build/busybox
fetch https://busybox.net/downloads/busybox-1.36.1.tar.bz2 \
  b8cc24c9574d809e7279c3be349795c5d5ceb6fdf19ca709f80cde50e47de314
tar xf archive && cd busybox-*
make defconfig > log 2>&1
# `tc` does not compile with newer headers of Linux.
sed -i -e 's/^# CONFIG_STATIC is.*/CONFIG_STATIC=y/' -e 's/^CONFIG_TC=y/CONFIG_TC=n/' \
  -e 's/^CONFIG_\(SHA1\|SHA256\)_HWACCEL=y/CONFIG_\1_HWACCEL=n/' .config
make -j"$(nproc)" >> log 2>&1
cp busybox_unstripped $bin/busybox

# SQLite, with its two test programs that need neither Tcl nor a file system to write to.
mkdir -p /build/sqlite && cd /build/sqlite
fetch https://www.sqlite.org/2024/sqlite-src-3450300.zip \
  ec0c959e42cb5f1804135d0555f8ea32be6ff2048eb181bccd367c8f53f185d1
unzip -q archive && cd sqlite-src-*
./configure --disable-shared --disable-tcl > log 2>&1
make sqlite3.c >> log 2>&1
options="-DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_ENABLE_RTREE
  -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_THREADSAFE=0"
gcc -O2 $options -c sqlite3.c -o sqlite3.o
gcc -O2 -static -I. /source/src/sql.c sqlite3.o -o $bin/sql -lm
gcc -O2 -static -I. $options test/speedtest1.c sqlite3.o -o $bin/speedtest1 -lm
if [ "$(uname -m)" = aarch64 ]; then
  make fuzzcheck LTLINK_EXTRAS=-all-static >> log 2>&1
  cp fuzzcheck $bin
  cp test/fuzzdata*.db $made/fuzz
fi
cp sqlite3.c sqlite3.h $made/src

# A small C compiler, twice: `tcc` compiles for ARM and runs what it made, `cc` compiles for x86-64 on
# both CPUs, so that both have the same to do. It expects a signed `char`, which ARM's is not. `cc-pie` is
# `cc` at another address in each process, as distributions build their programs.
mkdir -p /build/tcc && cd /build/tcc
fetch https://download.savannah.gnu.org/releases/tinycc/tcc-0.9.27.tar.bz2 \
  de23af78fca90ce32dff2dd45b3432b2334740bb9bb7b05bf60fdbfc396ceb9c
tar xf archive && cd tcc-*
# The option for musl is for the compiler of this CPU alone, hence the definition.
configure() { # OPTIONS
  ./configure --config-musl --extra-cflags="-O2 $1 -fsigned-char -DTCC_MUSL" \
    --extra-ldflags="$1" > log 2>&1
}
[ "$(uname -m)" = aarch64 ] && cc=x86_64-tcc || cc=tcc
configure "-static-pie -fPIE"
make $cc >> log 2>&1
cp $cc $bin/cc-pie
make clean >> log 2>&1
configure -static
headers() { # DIRECTORY: the C library's, but for the one that only a compiler can have
  mkdir -p "$1"
  cp -r /usr/include/*.h /usr/include/bits /usr/include/sys "$1"
  cp include/stdarg.h "$1"
}
if [ "$(uname -m)" = aarch64 ]; then
  make tcc libtcc1.a $cc >> log 2>&1
  cp tcc $bin
  cp $cc $bin/cc
  headers $made/tcc/include
  cp libtcc1.a $made/tcc
else
  make $cc >> log 2>&1
  cp $cc $bin/cc
  headers /made/cc/include
  $bin/cc -B/made/cc -nostdinc -I/made/cc/include -DLONGDOUBLE_TYPE=double -E /made/src/sqlite3.c |
    python3 /source/enlarge.py > /made/src/large.c
fi

# Python, with the modules of its library that are C built in, and the others in one archive.
mkdir -p /build/python && cd /build/python
fetch https://www.python.org/ftp/python/3.12.8/Python-3.12.8.tar.xz \
  c909157bb25ec114e5869124cc2a9c4a4d4c1e957ca4ff553f1edc692101154e
tar xf archive && cd Python-*
./configure --disable-shared --disable-test-modules --without-ensurepip LDFLAGS=-static \
  LINKFORSHARED=" " MODULE_BUILDTYPE=static py_cv_module__ctypes=n/a > log 2>&1
make -j"$(nproc)" LDFLAGS=-static LINKFORSHARED=" " python pybuilddir.txt >> log 2>&1
cp python $bin
if [ $made != /made ]; then
  mkdir -p /made/signed
  cp $bin/* /made/signed
  exit
fi
# How it was built, which its own tests ask for.
mkdir -p /made/python/lib/python3.12
cp "$(cat pybuilddir.txt)"/_sysconfigdata_*.py /made/python/lib/python3.12
cd Lib && python3 - << 'PYTHON'
import os, zipfile

with zipfile.ZipFile("/made/python/lib/python312.zip", "w", zipfile.ZIP_DEFLATED) as archive:
    for directory, inner, files in os.walk("."):
        inner[:] = sorted(set(inner) - {"__pycache__", "ensurepip", "idlelib", "lib2to3", "tkinter", "turtledemo"})
        for file in sorted(files):
            if file.endswith(".py"):
                archive.write(os.path.join(directory, file))
PYTHON

# Text for the loads: 16 MiB of lines of words, of which some are far more common than others.
python3 - << 'PYTHON'
import random

random.seed(1)
letters = "etaoinshrdlucmfwypvbgkjqxz"
words = ["".join(random.choices(letters, weights=range(26, 0, -1), k=random.randint(1, 11))) for _ in range(20000)]
shares = [1 / (rank + 1) for rank in range(len(words))]
with open("/made/text", "w") as text:
    left = 16 << 20
    while left > 0:
        line = " ".join(random.choices(words, shares, k=random.randint(1, 16))) + "\n"
        text.write(line)
        left -= len(line)
PYTHON
