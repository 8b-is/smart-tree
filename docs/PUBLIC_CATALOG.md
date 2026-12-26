# The public standardgalactic catalog

The Hub serves an embedded snapshot at `/standardgalactic/`. Visitors can find projects by name, description, language and topic. Filters and page numbers round-trip in the URL. The browser does the filtering. A shared URL can include the search words, so avoid putting private terms in it.

Only public GitHub repository metadata appears here. The catalog has no dependency on the local source folder, Circle keys, source-code index, archive grants or embedding server. A catalog link opens GitHub. Check each project's license before reusing its contents.

## Refresh a snapshot

From the Smart Tree root, use a GitHub CLI installation with sufficient public API allowance. A full pass uses about one request per hundred projects plus two count reads. Each invocation starts a fresh pass. It refuses inconsistent owner, visibility, URL, page sizes, duplicate names or a changed public count. A pass covers a time interval. Equal counts cannot prove that upstream metadata stayed fixed throughout it.

```sh
review=$(mktemp -d)
python3 -IB scripts/standardgalactic.py "$review/catalog.json"
sha256sum "$review/catalog.json"
```

Review the count, timestamp, schema, sample entries and any removals in the temporary file. If a public record needs urgent removal, rebuild and replace the served catalog. Prior versions may remain in Git history and in visitors' caches. The loader validates fields and constructs each GitHub link from the fixed owner and project name.

In a clean release worktree, copy the reviewed file to `src/hub/web/standardgalactic/catalog.json`. Check that the diff contains only expected changes. Run the following checks and follow [Hub operations](HUB_OPERATIONS.md) for the service update and rollback. A new binary is necessary because the catalog is compiled into the Hub.

```sh
python3 -IB scripts/test_standardgalactic.py
cargo test --locked --no-default-features --lib --bin st-hub hub::
cargo build --locked --release --no-default-features --bin st-hub
python3 scripts/test_hub.py --binary target/release/st-hub --browser
```

Check the served JSON digest, a project search and a copied link after deployment. The route without a trailing slash must preserve the query when redirected. Existing archive and recall state should remain unchanged.
