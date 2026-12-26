/* digest NAME FILE...: the digest of each file, by OpenSSL, which uses the CPU's own instructions for
   it where there are any. */
#include <openssl/evp.h>
#include <stdio.h>

int main(int count, char **arguments) {
	static unsigned char buffer[1 << 16];
	const EVP_MD *kind = count > 2 ? EVP_get_digestbyname(arguments[1]) : 0;
	if (!kind) return 2;
	for (int i = 2; i < count; i++) {
		FILE *file = fopen(arguments[i], "rb");
		EVP_MD_CTX *context = EVP_MD_CTX_new();
		unsigned char digest[EVP_MAX_MD_SIZE];
		unsigned length = 0;
		if (!file || !context || !EVP_DigestInit_ex(context, kind, 0)) return 1;
		for (size_t got; (got = fread(buffer, 1, sizeof buffer, file));)
			EVP_DigestUpdate(context, buffer, got);
		EVP_DigestFinal_ex(context, digest, &length);
		for (unsigned at = 0; at < length; at++) printf("%02x", digest[at]);
		printf("  %s\n", arguments[i]);
		EVP_MD_CTX_free(context);
		fclose(file);
	}
	return 0;
}
