# Makes a large source of a preprocessed one: ten times the same, each time with a number of its own
# behind every name.
import re, sys

keep = set("""auto break case char const continue default do double else enum extern float for goto if inline int
long register restrict return short signed sizeof static struct switch typedef union unsigned void volatile while _Bool
__alignof__ __typeof__ __asm__ __attribute__ __extension__ __inline __inline__ __restrict __volatile__""".split())
token = re.compile(r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'|\.?[0-9][\w.]*(?:(?<=[eE])[+-]\w+)?|[A-Za-z_]\w*|\n(?:# [^\n]*|[ \t]*(?=\n))')


def rename(match):
    text = match[0]
    if text[0] == "\n":
        return ""
    if text[0].isdigit() and "." in text:
        # A long double has other digits on each CPU.
        return text.rstrip("L")
    if not (text[0].isalpha() or text[0] == "_") or text in keep or text.startswith("__builtin"):
        return text
    return f"{text}_{copy}"


source = "\n" + sys.stdin.read()
for copy in range(10):
    print(token.sub(rename, source))
