#!/bin/zsh
# Download N public LIDC-IDRI CT cases (one CT series each) and the radiologists' outline XMLs from
# The Cancer Imaging Archive. Licence: CC BY 3.0, cite the data (doi:10.7937/K9/TCIA.2015.LO9QL9SX)
# and Armato et al., Med Phys 2011;38(2):915-31.
# Usage: bench/fetch_lidc.sh [LAST=10] [DIR=~/viewer-bench/lidc] [FIRST=1]
#   e.g. held-out cases: bench/fetch_lidc.sh 50 ~/viewer-bench/lidc-holdout 11
set -e
n=${1:-10}; dir=${2:-$HOME/viewer-bench/lidc}; api=https://services.cancerimagingarchive.net/nbia-api/services/v1; get() { curl -sf --retry 4 --retry-all-errors --retry-delay 10 "$@"; }
mkdir -p "$dir/xml"
[ -d "$dir/xml/tcia-lidc-xml" ] || { curl -sfL -o "$dir/xml.zip" https://www.cancerimagingarchive.net/wp-content/uploads/LIDC-XML-only.zip && unzip -q -o "$dir/xml.zip" -d "$dir/xml" && rm "$dir/xml.zip"; }
for i in $(seq ${3:-1} $n); do
  p=$(printf "LIDC-IDRI-%04d" $i)
  [ -d "$dir/$p" ] && { echo "$p: have it"; continue; }
  uid=$(get "$api/getSeries?Collection=LIDC-IDRI&PatientID=$p" | python3 -c "import json,sys; s=max((s for s in json.load(sys.stdin) if s.get('Modality')=='CT'), key=lambda s: s.get('ImageCount',0)); print(s['SeriesInstanceUID'])") || { echo "$p: no CT"; continue; }
  sleep 2; get -o "$dir/$p.zip" "$api/getImage?SeriesInstanceUID=$uid" && mkdir -p "$dir/$p" && unzip -q -o "$dir/$p.zip" -d "$dir/$p" && rm "$dir/$p.zip" && echo "$p: $(ls "$dir/$p" | wc -l | tr -d ' ') files"
done
