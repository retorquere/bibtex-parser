#!/bin/bash

set -e
set -x

npm run build

pids=()
for sc in on+guess on off; do
  for cp in as-needed off strict; do
    for pq in P p; do
      ./test/run.js --sc $sc --cp $cp -$pq --big --snap --force &
      pids+=("$!")
    done
  done
done

failed=0
for pid in "${pids[@]}"; do
  wait "$pid" || failed=1
done
node test/unicode2latex-fixtures.js --snap --force || failed=1
exit "$failed"
