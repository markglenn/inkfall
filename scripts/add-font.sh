#!/usr/bin/env bash
# Add a book typeface to the card: convert TTF/OTF files with inkfall-fontgen
# into sdcard/fonts/NAME/ (regular.ifnt, bold.ifnt, italic.ifnt,
# bold-italic.ifnt). The folder's name is what Settings > Typeface shows; the
# next start finds it.
#
#   scripts/add-font.sh NAME DIR                 # styles picked from the file names
#   scripts/add-font.sh NAME --regular F [--bold F] [--italic F] [--bold-italic F]
#
# DIR: a font's folder as it comes (Google Fonts, a release zip unpacked):
# static files named *-Regular, *-Bold, *-Italic, *-BoldItalic (also in a
# static/ folder), or variable files (*[wght]*), used at weights 400 and 700.
# A file may end in @AXES for a variable font's settings, as fontgen's --axes:
#   --regular 'Literata[opsz,wght].ttf@wght=400,opsz=12'
# Options:
#   --license F   copy F into the folder (default: OFL.txt or LICENSE* next
#                 to the regular file)
#   --card DIR    the card (default: $INKFALL_CARD or sdcard/)
#   -- ...        the rest goes to every inkfall-fontgen run (--charset all, ...)
set -euo pipefail
here=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

usage() { sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-2}"; }
die() { echo "add-font: $*" >&2; exit 1; }

[ $# -ge 1 ] || usage
case $1 in -h|--help) usage 0 ;; esac
name=$1; shift
case $name in ""|.*|*/*) die "the name can't be empty, start with '.' or have '/' in it" ;; esac

# Works in bash 3.2, macOS's own: no associative arrays, so each style has a
# variable (style_bold_italic); and an empty array is unset there under set -u,
# hence ${a[@]+"${a[@]}"}.
styles="regular bold italic bold-italic"
style_regular="" style_bold="" style_italic="" style_bold_italic=""
get_style() { local v=style_${1//-/_}; printf '%s' "${!v}"; }
set_style() { printf -v "style_${1//-/_}" '%s' "$2"; }
license="" card=${INKFALL_CARD:-$here/sdcard} dir="" extra=()
while [ $# -gt 0 ]; do
  case $1 in
    --regular|--bold|--italic|--bold-italic) [ $# -ge 2 ] || die "$1 needs a file"; set_style "${1#--}" "$2"; shift 2 ;;
    --license) license=$2; shift 2 ;;
    --card) card=$2; shift 2 ;;
    --) shift; extra=("$@"); break ;;
    -h|--help) usage 0 ;;
    -*) die "unknown option $1" ;;
    *) [ -z "$dir" ] || die "one folder only"; dir=$1; shift ;;
  esac
done

# Pick the styles from a folder's file names.
if [ -n "$dir" ]; then
  [ -d "$dir" ] || die "$dir is not a folder"
  shopt -s nullglob nocaseglob
  find_one() { # the first file matching any of the patterns, in DIR or DIR/static
    local p f
    for p in "$@"; do
      for f in "$dir"/$p "$dir"/static/$p; do echo "$f"; return; done
    done
  }
  ext='@(ttf|otf)'
  shopt -s extglob
  pick() { [ -n "$(get_style "$1")" ] || { local f; f=$(find_one "${@:2}"); [ -z "$f" ] || set_style "$1" "$f"; }; }
  pick regular "*-Regular.$ext" "*_Regular.$ext"
  pick bold "*-Bold.$ext" "*_Bold.$ext"
  pick italic "*-Italic.$ext" "*_Italic.$ext"
  pick bold-italic "*-BoldItalic.$ext" "*_BoldItalic.$ext" "*-Bold-Italic.$ext"
  # Variable fonts: an upright and an italic file with a wght axis.
  if [ -z "$style_regular" ]; then
    up=$(for f in "$dir"/*\[*wght*\]*.$ext; do case ${f##*/} in (*[Ii]talic*) ;; (*) echo "$f"; break ;; esac; done)
    it=$(for f in "$dir"/*[Ii]talic*\[*wght*\]*.$ext; do echo "$f"; break; done)
    if [ -n "$up" ]; then style_regular="$up@wght=400"; style_bold="$up@wght=700"; fi
    if [ -n "$it" ]; then style_italic="$it@wght=400"; style_bold_italic="$it@wght=700"; fi
  fi
  shopt -u nullglob nocaseglob extglob
fi
[ -n "$style_regular" ] || die "no regular face (give --regular, or a folder with a *-Regular.ttf or a variable *[wght].ttf)"

out=$card/fonts/$name
for s in $styles; do
  f=$(get_style "$s") f=${f%@*}
  [ -z "$f" ] || [ -f "$f" ] || die "$s: no such file $f"
done

cargo build -q --release -p inkfall-fontgen --manifest-path "$here/Cargo.toml"
gen=$here/target/release/inkfall-fontgen
mkdir -p "$out"
for s in $styles; do
  spec=$(get_style "$s")
  if [ -z "$spec" ]; then
    rm -f "$out/$s.ifnt"
    continue
  fi
  file=${spec%@*} axes=()
  [ "$spec" = "$file" ] || axes=(--axes "${spec##*@}")
  echo "$name $s: ${file##*/} ${axes[*]-}"
  "$gen" "$file" "$out/$s.ifnt" --render aa ${axes[@]+"${axes[@]}"} ${extra[@]+"${extra[@]}"}
done

# The license goes with the font.
if [ -z "$license" ]; then
  src=$(dirname -- "${style_regular%@*}")
  for f in "$src"/OFL.txt "$src"/LICENSE* "$src"/../OFL.txt "$src"/../LICENSE*; do
    [ -f "$f" ] && { license=$f; break; }
  done
fi
if [ -n "$license" ]; then
  cp -- "$license" "$out/LICENSE.txt"
else
  echo "add-font: no license file found; add one with --license (most free fonts need it shipped with them)" >&2
fi
du -sh "$out" | sed "s|$card/||"
