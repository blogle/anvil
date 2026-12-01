#!/usr/bin/env bash
# Curator-only materialization. Keep every downloaded row and private patch
# outside tracked sources so Nix cannot import them into the agent's store.
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
private="$root/eval/private"
revision=babb27e45e072219195db7a744bbf0d3c1a36e56
mkdir -p "$private/dataset"

for manifest in "$root"/eval/fixtures/*/manifest.json; do
    id="$(jq -r .instance_id "$manifest")"
    split="$(jq -r '.dataset_revision | capture("split=(?<split>[^ ]+)").split' "$manifest")"
    case "$split" in test|verified) ;; *) exit 2 ;; esac
    parquet="$private/dataset/$split.parquet"
    if ! test -f "$parquet"; then
        curl --fail --location --retry 2 \
            "https://huggingface.co/datasets/SWE-bench-Live/SWE-bench-Live/resolve/$revision/data/$split-00000-of-00001.parquet" \
            --output "$parquet.part"
        mv "$parquet.part" "$parquet"
    fi
    row="$private/dataset/$id.json"
    # The fixed fixture identifiers contain only repository-name characters.
    case "$id" in *[!a-zA-Z0-9_-]*) exit 2 ;; esac
    duckdb -c "COPY (SELECT to_json(t) FROM read_parquet('$parquet') t WHERE instance_id='$id') TO '$row';"
    cargo run --quiet -p anvil-eval -- import-private \
        --fixture "$(dirname "$manifest")" --row "$row"
done
