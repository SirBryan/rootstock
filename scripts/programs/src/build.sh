# A small build, as `make` does one: a process for each of 64 files, a look at what is up to date, and a link.
# Started as `busybox sh src/build.sh`, in the directory with the programs of one CPU or of several.
for programs in programs x86_64 aarch64; do
  "$programs/busybox" true 2>/dev/null && break
done
at=$("$programs/busybox" mktemp -d /tmp/build.XXXXXX) || exit 1
compile() { "$programs/cc" -Bcc -nostdinc -Icc/include "$@" || exit 1; }

n=0
while [ $n -lt 64 ]; do
  source=$at/part$n.c
  {
    echo '#include <stdio.h>'
    echo '#include <stdlib.h>'
    echo '#include <string.h>'
    echo "struct part$n { char name[32]; int count; struct part$n *next; };"
    echo "static struct part$n *all;"
    echo "int add$n(const char *name) {"
    echo "  struct part$n *p;"
    echo "  for (p = all; p; p = p->next) if (!strcmp(p->name, name)) return ++p->count;"
    echo "  p = calloc(1, sizeof *p);"
    echo "  strncpy(p->name, name, sizeof p->name - 1);"
    echo "  p->next = all; all = p; return p->count = $n;"
    echo "}"
    echo "void show$n(void) { struct part$n *p; for (p = all; p; p = p->next) printf(\"%s %d\\n\", p->name, p->count); }"
  } > "$source"
  n=$((n + 1))
done

# Everything, and then nothing.
for time in first second; do
  for source in "$at"/*.c; do
    object=${source%.c}.o
    if ! [ "$object" -nt "$source" ]; then
      compile -c "$source" -o "$object"
    fi
  done
done
compile -r "$at"/*.o -o "$at/whole"
# Without the names in it, which are others each time.
"$programs/busybox" wc -c < "$at/part7.o"
"$programs/busybox" rm -r "$at"
