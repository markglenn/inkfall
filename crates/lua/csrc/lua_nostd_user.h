/*
** Included by lua.h through LUA_USER_H (set in build.rs), after luaconf.h.
** Routes everything Lua would send to stdio, and its seed source, to
** functions the Rust side provides, so the core and the safe libraries
** need no FILE*, stdout or time().
*/
#ifndef lua_nostd_user_h
#define lua_nostd_user_h

#include <stddef.h>

/* stream: 1 = normal output (print), 2 = errors and warnings */
void lua_nostd_output(int stream, const char *s, size_t len);
void lua_nostd_writeerror(const char *fmt, const char *p);
unsigned int lua_nostd_seed(void);

#define lua_writestring(s,l)       lua_nostd_output(1, (s), (l))
#define lua_writeline()            lua_nostd_output(1, "\n", 1)
#define lua_writestringerror(s,p)  lua_nostd_writeerror((s), (p))
#define luai_makeseed()            lua_nostd_seed()

#endif
