/* Flat functions over FreeType for Rust: fixed-width types only, so the
 * Rust side never copies FreeType's struct layouts (whose `long`s change
 * size between the PC and the chip). */
#include <ft2build.h>
#include FT_FREETYPE_H
#include FT_MULTIPLE_MASTERS_H
#include FT_DRIVER_H
#include FT_MODULE_H

#include "inkfall_ft.h"

int ift_open(const unsigned char *data, int64_t len, FT_Library *lib, FT_Face *face) {
  int err = FT_Init_FreeType(lib);
  if (err) return err;
  err = FT_New_Memory_Face(*lib, data, (FT_Long)len, 0, face);
  if (err) FT_Done_FreeType(*lib);
  return err;
}

void ift_close(FT_Library lib, FT_Face face) {
  FT_Done_Face(face);
  FT_Done_FreeType(lib);
}

const char *ift_error(int err) {
  const char *s = FT_Error_String(err);
  return s ? s : "unknown FreeType error";
}

int32_t ift_em_size(FT_Face face) { return face->units_per_EM; }

uint32_t ift_char_index(FT_Face face, uint32_t c) { return FT_Get_Char_Index(face, c); }

int ift_set_pixel_size(FT_Face face, uint32_t px, int64_t *ascender, int64_t *descender, int64_t *height) {
  int err = FT_Set_Pixel_Sizes(face, 0, px);
  if (err) return err;
  *ascender = face->size->metrics.ascender;
  *descender = face->size->metrics.descender;
  *height = face->size->metrics.height;
  return 0;
}

int ift_load(FT_Face face, uint32_t glyph, int by_index, int32_t flags, int render, struct ift_slot *out) {
  int err = by_index ? FT_Load_Glyph(face, glyph, flags) : FT_Load_Char(face, glyph, flags);
  if (err) return err;
  FT_GlyphSlot slot = face->glyph;
  if (render && (err = FT_Render_Glyph(slot, FT_RENDER_MODE_NORMAL))) return err;
  int pitch = slot->bitmap.pitch;
  out->buffer = slot->bitmap.buffer;
  out->width = slot->bitmap.width;
  out->rows = slot->bitmap.rows;
  out->pitch = pitch < 0 ? -pitch : pitch;
  out->left = slot->bitmap_left;
  out->top = slot->bitmap_top;
  out->advance_x = slot->advance.x;
  out->linear_hori_advance = slot->linearHoriAdvance;
  return 0;
}

int ift_axis_count(FT_Library lib, FT_Face face, uint32_t *count) {
  FT_MM_Var *mm;
  int err = FT_Get_MM_Var(face, &mm);
  if (err) return err;
  *count = mm->num_axis;
  FT_Done_MM_Var(lib, mm);
  return 0;
}

int ift_axes(FT_Library lib, FT_Face face, uint32_t *tags, int64_t *minimum, int64_t *def, int64_t *maximum, uint32_t count) {
  FT_MM_Var *mm;
  int err = FT_Get_MM_Var(face, &mm);
  if (err) return err;
  for (uint32_t i = 0; i < count && i < mm->num_axis; i++) {
    tags[i] = (uint32_t)mm->axis[i].tag;
    minimum[i] = mm->axis[i].minimum;
    def[i] = mm->axis[i].def;
    maximum[i] = mm->axis[i].maximum;
  }
  FT_Done_MM_Var(lib, mm);
  return 0;
}

int ift_set_design(FT_Face face, const int64_t *coords, uint32_t count) {
  FT_Fixed fixed[16];
  if (count > 16) return FT_Err_Invalid_Argument;
  for (uint32_t i = 0; i < count; i++) fixed[i] = (FT_Fixed)coords[i];
  return FT_Set_Var_Design_Coordinates(face, count, fixed);
}

/* The auto-hinter's styles, as its own tables list them (afstyles.h): each
 * one's script (afscript.h's short name) and whether it is the script's
 * default coverage rather than an OpenType feature's. */
#include "afglobal.h"

#undef SCRIPT
#define SCRIPT( s, S, d, h, H, ss ) #s,
static const char *const ift_script_names[] = {
#include "afscript.h"
};

#undef STYLE
#define STYLE( s, S, d, ws, sc, bss, c ) { sc, c == AF_COVERAGE_DEFAULT },
static const struct { int script; int dflt; } ift_styles[] = {
#include "afstyles.h"
};

uint32_t ift_style_count(void) { return sizeof ift_styles / sizeof ift_styles[0]; }

const char *ift_style_script(uint32_t style) { return ift_script_names[ift_styles[style].script]; }

int ift_style_is_default(uint32_t style) { return ift_styles[style].dflt; }

/* The default-coverage style of the auto-hinter's script property `name`
 * ("fallback-script", "default-script"); -1 if there's none. */
static int ift_script_style(FT_Library lib, const char *name) {
  FT_UInt script;
  if (FT_Property_Get(lib, "autofitter", name, &script)) return -1;
  for (uint32_t i = 0; i < ift_style_count(); i++)
    if (ift_styles[i].script == (int)script && ift_styles[i].dflt) return (int)i;
  return -1;
}

/* The style glyphs no script covers get. */
int ift_fallback_style(FT_Library lib) { return ift_script_style(lib, "fallback-script"); }

/* The style of the default script, for OpenType features of no script. */
int ift_default_style(FT_Library lib) { return ift_script_style(lib, "default-script"); }

/* The auto-hinter's style for each glyph of `face` (its glyph-to-script
 * map, made now if not yet), which it reads when hinting: writable. */
int ift_style_map(FT_Library lib, FT_Face face, uint16_t **map, uint32_t *count) {
  FT_Prop_GlyphToScriptMap prop;
  prop.face = face;
  int err = FT_Property_Get(lib, "autofitter", "glyph-to-script-map", &prop);
  if (err) return err;
  *map = prop.map;
  *count = (uint32_t)face->num_glyphs;
  return 0;
}
