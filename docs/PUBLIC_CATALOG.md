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

## Startup and maintenance

The catalog, homepage, documentation and style assets can be served while the Hub loads the archive. During this phase the API, Git, TLS authorization, feedback and health routes return HTTP 503 with a five-second retry hint. The homepage retries only its two initial reads. A successful static request therefore does not establish archive readiness.

The native journal is replayed in order with bounded batches and one read of each record. Current consent and generation IDs are selected from SQLite before recall vectors are accepted. A malformed historical chunk or inconsistent chunk ID causes loading to fail closed, even when a newer record would replace it. Verify old journals on a private copy before switching. Keep the prior release and the original data in place.

Measure readiness with the real archive size. An empty test store can become ready in milliseconds, while the previous release needed several minutes for a large collection. Give a working process time to complete the load. Check both routes, the expected totals at `/api/v1/stats`, a known public query, and the ability to follow a project link. Keep the public project count distinct from the number of opted-in searchable archives.
