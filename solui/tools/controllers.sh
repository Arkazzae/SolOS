#!/bin/sh
# Render the controller diagrams with librsvg and ImageMagick, offline.
set -eu
cd "$(dirname "$0")"
css=$(mktemp)
trap 'rm -f "$css"' EXIT
for model in ps4 ps5; do
	for mode in pad pair power accept; do
		{
			case "$model" in
				ps5) echo '.ps4 { display: none }' ;;
				ps4) echo '.ps5 { display: none } .square{stroke:#f2a4d5} .circle{stroke:#ff8c8a} .triangle{stroke:#63e1d3} .cross{stroke:#83afff}' ;;
			esac
			case "$mode" in
				pad) echo '.pair,.power,.accept { display: none }' ;;
				pair) echo '.accept { display: none }' ;;
				power) echo '.pair,.accept { display: none }' ;;
				accept) echo '.pair,.power { display: none }' ;;
			esac
		} > "$css"
		rsvg-convert -s "$css" controllers.svg |
			magick png:- -strip -define webp:lossless=true "../assets/illo/$model-$mode.webp"
	done
done
