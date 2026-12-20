#include <stdint.h>

/* A loaded glyph: its bitmap as FreeType left it, and advances. */
struct ift_slot {
  const unsigned char *buffer;
  uint32_t width, rows, pitch;
  int32_t left, top;
  int64_t advance_x;           /* 26.6 */
  int64_t linear_hori_advance; /* 16.16 */
};
