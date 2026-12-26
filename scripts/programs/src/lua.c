/* Runs one file of Lua: Alpine has the interpreter as a library alone, where it is static. */
#include <lauxlib.h>
#include <lualib.h>
#include <stdio.h>

int main(int count, char **arguments) {
	if (count < 2) return 2;
	lua_State *state = luaL_newstate();
	luaL_openlibs(state);
	if (!luaL_dofile(state, arguments[1])) return 0;
	puts(lua_tostring(state, -1));
	return 1;
}
