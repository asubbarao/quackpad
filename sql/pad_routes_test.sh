#!/bin/zsh
# harness: scratch DuckLake + pad.sql + pad_routes.sql + serve + walkthrough over HTTP
set -u
WT=$(cd "$(dirname "$0")/.." && pwd)
D=$HOME/tmp/padtest/routes
rm -rf $D; mkdir -p $D
sed "s#ducklake:~/.duck/pad.ducklake#ducklake:$D/pad.ducklake#; s#'~/.duck/pad_data/'#'$D/data/'#" $WT/sql/pad.sql > $D/pad.sql
{
  cat $D/pad.sql
  cat $WT/sql/pad_routes.sql
  echo "SELECT * FROM quackapi_serve(29330, host := '127.0.0.1');"
  cat $WT/sql/pad_routes_walkthrough.sql
  echo "SELECT * FROM quackapi_stop(29330);"
} > $D/all.sql
duckdb -init /dev/null < $D/all.sql > $D/out.txt 2>&1
echo "exit=$?"
grep -v -E "WHY|^quackapi|^memory|^preserve|^pg_|^enable|^threads|^http |^access|^health|^quack |\"type\":\"access\"|^Route |^│ Route|^┌|^└|^├" $D/out.txt
