#include <stdio.h>

int main(int count, char **arguments) {
	printf("hello %d %s\n", count, count > 1 ? arguments[1] : "-");
	return 0;
}
