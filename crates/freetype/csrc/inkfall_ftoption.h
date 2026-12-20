/* FreeType's options for Inkfall: its defaults, less what needs another
 * library or the operating system. Nothing here changes how a glyph is
 * hinted or rendered. */
#include <freetype/config/ftoption.h>

/* Fonts come from memory, never a path (no stdio); no environment. */
#define FT_CONFIG_OPTION_DISABLE_STREAM_SUPPORT
#undef FT_CONFIG_OPTION_ENVIRONMENT_PROPERTIES
#undef FT_CONFIG_OPTION_MAC_FONTS
#undef FT_CONFIG_OPTION_GUESSING_EMBEDDED_RFORK
#undef FT_CONFIG_OPTION_INCREMENTAL
/* No zlib or LZW (WOFF and compressed PCF fonts aren't read). */
#undef FT_CONFIG_OPTION_USE_ZLIB
#undef FT_CONFIG_OPTION_USE_LZW
/* No colour glyphs. */
#undef FT_CONFIG_OPTION_SVG
#undef TT_CONFIG_OPTION_COLOR_LAYERS
#undef TT_CONFIG_OPTION_BDF
/* The CJK and Indic auto-hinting stay in: besides those scripts, CJK's is
 * the fallback for glyphs of no known script (like the trade mark sign),
 * so leaving it out changes them. */

/* Messages for errors ("invalid glyph index"), not only numbers. */
#define FT_CONFIG_OPTION_ERROR_STRINGS
