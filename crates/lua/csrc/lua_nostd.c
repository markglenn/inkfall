/*
** The few pieces of glue that must be C.
**
** Lua raises errors with longjmp. Jumping over Rust frames is undefined
** behaviour, so Rust never calls lua_error: a Rust callback returns a status
** and the C function below raises the error after the Rust frame is gone.
*/
#include <stdio.h>

#include "lua.h"
#include "lauxlib.h"

/* Implemented in Rust (src/lib.rs). */
int lua_nostd_dispatch(lua_State *L);


void lua_nostd_writeerror(const char *fmt, const char *p) {
  char buf[256];
  int n = snprintf(buf, sizeof(buf), fmt, p);
  if (n < 0)
    return;
  if ((size_t)n >= sizeof(buf))
    n = (int)sizeof(buf) - 1;
  lua_nostd_output(2, buf, (size_t)n);
}


/* Entry point of every Rust callback; upvalue 1 is the callback's userdata.
** On error, Rust leaves the error object on top and returns -1. */
static int call_rust(lua_State *L) {
  int n = lua_nostd_dispatch(L);
  if (n < 0)
    return lua_error(L);
  return n;
}

/* [-1, +1]: pops the callback userdata, pushes a closure over it. */
void lua_nostd_pushcallback(lua_State *L) {
  lua_pushcclosure(L, call_rust, 1);
}


/* Message handler for lua_pcall: adds a traceback to string errors. */
int lua_nostd_msgh(lua_State *L) {
  const char *msg = lua_tostring(L, 1);
  if (msg == NULL)
    return 1;  /* keep non-string error objects as they are */
  luaL_traceback(L, L, msg, 1);
  return 1;
}


/* load() that only accepts source text. Malformed bytecode can crash the
** VM, so binary chunks are refused whatever mode the script asks for.
** Upvalue 1 is the original load. */
static int text_only_load(lua_State *L) {
  int n = lua_gettop(L);
  if (n < 3)
    lua_settop(L, 3);  /* keeps 'env' (index 4) absent */
  lua_pushliteral(L, "t");
  lua_replace(L, 3);
  lua_pushvalue(L, lua_upvalueindex(1));
  lua_insert(L, 1);
  lua_call(L, lua_gettop(L) - 1, LUA_MULTRET);
  return lua_gettop(L);
}

/* After the base library is open: make load() text-only and, unless file
** access was asked for, drop the functions that read files. */
void lua_nostd_harden_base(lua_State *L, int keep_files) {
  lua_pushglobaltable(L);
  lua_getfield(L, -1, "load");
  lua_pushcclosure(L, text_only_load, 1);
  lua_setfield(L, -2, "load");
  if (!keep_files) {
    lua_pushnil(L);
    lua_setfield(L, -2, "dofile");
    lua_pushnil(L);
    lua_setfield(L, -2, "loadfile");
  }
  lua_pop(L, 1);
}


/* Instruction budget: a count hook that stops the code running once it has
** used its instructions, and keeps stopping it (every instruction) until the
** budget is lifted, so a script that catches the error with pcall can't run
** on. The message is LUA_NOSTD_BUDGET (src/lib.rs's BUDGET_EXCEEDED), with
** no position, so Rust can tell it from other errors. */
#define LUA_NOSTD_BUDGET "instruction budget exceeded"

static void budget_hook(lua_State *L, lua_Debug *ar) {
  (void)ar;
  lua_sethook(L, budget_hook, LUA_MASKCOUNT, 1);
  lua_pushliteral(L, LUA_NOSTD_BUDGET);
  lua_error(L);
}

/* count > 0: stop after that many instructions; else no budget. */
void lua_nostd_set_budget(lua_State *L, int count) {
  if (count > 0)
    lua_sethook(L, budget_hook, LUA_MASKCOUNT, count);
  else
    lua_sethook(L, NULL, 0, 0);
}
