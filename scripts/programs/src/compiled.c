/* Compiled by tcc in memory, and run there at once: new code in a process that already runs. There is
   no C library in it, as this tcc can't link one, so all it says is its status. */
typedef unsigned long size_t;

void *memset(void *to, int byte, size_t count) {
	for (size_t i = 0; i < count; i++) ((char *)to)[i] = byte;
	return to;
}

void *memmove(void *to, const void *from, size_t count) {
	char *a = to;
	const char *b = from;
	if (a < b)
		for (size_t i = 0; i < count; i++) a[i] = b[i];
	else
		while (count--) a[count] = b[count];
	return to;
}

struct pair {
	int whole;
	double part;
	char filler[80];
};

static struct pair divide(int n) {
	struct pair pair = {n, n / 3.0};
	pair.filler[79] = n;
	return pair;
}

static int fibonacci(int n) {
	return n < 2 ? n : fibonacci(n - 1) + fibonacci(n - 2);
}

int main(int count, char **arguments) {
	unsigned long hash = 5381;
	for (int i = 0; i < 100000; i++) hash = hash * 33 ^ i;
	for (int i = 0; i < 1000; i++) {
		struct pair pair = divide(i);
		hash = hash * 33 ^ (unsigned long)(pair.part * 1e6) ^ pair.filler[79];
	}
	for (const char *at = arguments[count - 1]; *at; at++) hash = hash * 33 ^ *at;
	hash ^= hash >> 32;
	hash ^= hash >> 16;
	return (hash ^ hash >> 8 ^ fibonacci(20)) & 255;
}
