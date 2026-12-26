/* A database in memory: made, indexed, changed, joined and checked. */
#include <sqlite3.h>
#include <stdio.h>

static const char *const statements =
	"create table t(a integer primary key, b text, c real);"
	"with recursive n(i) as (select 1 union all select i + 1 from n where i < 20000)"
	" insert into t select i, printf('%x-%d', i * 7919 % 10007, i), i * 1.5 / 7 from n;"
	"create index tb on t(b);"
	"select count(*), sum(a), round(avg(c), 6), min(b), max(b) from t;"
	"select a, b from t where b like '1f%' order by b limit 5;"
	"select substr(b, 1, 1) k, count(*), round(total(c), 3) from t group by k order by k;"
	"update t set c = c * 2 where a % 3 = 0;"
	"delete from t where a % 5 = 0;"
	"select count(*), round(sum(c), 4) from t;"
	"select a.a, b.a from t a join t b on a.b = b.b where a.a < 20 order by 1;"
	"pragma integrity_check;"
	"select length(randomblob(4)), upper('abc'), sqlite_version();";

static int row(void *none, int count, char **values, char **names) {
	(void)none, (void)names;
	for (int i = 0; i < count; i++) printf("%s%s", i ? "|" : "", values[i] ? values[i] : "NULL");
	puts("");
	return 0;
}

int main(void) {
	sqlite3 *database;
	char *error = 0;
	sqlite3_open(":memory:", &database);
	int result = sqlite3_exec(database, statements, row, 0, &error);
	if (result) printf("error %d %s\n", result, error);
	sqlite3_close(database);
	return result;
}
