"""Generate a new public catalog in one pass. Run tests before installing the file."""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

OWNER = 'standardgalactic'
BASE = 'users/' + OWNER
MAXIMUM = 200_000


def require(ok):
    if not ok:
        raise ValueError("Incomplete or inconsistent public GitHub metadata")


def get(endpoint):
    result = subprocess.run(
        ['gh', 'api', '--method', 'GET', '--hostname', 'github.com', endpoint],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=90,
        env={**os.environ, 'GH_PROMPT_DISABLED': '1'},
    )
    if result.returncode:
        raise RuntimeError("GitHub read failed. Check gh authentication and rate limits.")
    return json.loads(result.stdout)


def clean(value, limit):
    require(value is None or isinstance(value, str))
    return ''.join(c for c in value or '' if c.isprintable())[:limit]


def project(raw):
    require(isinstance(raw, dict) and raw.get('private') is False)
    require(raw.get('visibility') == 'public')
    name = raw['name']
    require(isinstance(name, str) and re.fullmatch(r'[A-Za-z0-9_.-]{1,100}', name))
    require(name not in ('.', '..'))
    full = f'{OWNER}/{name}'.lower()
    require(raw['owner']['login'].lower() == OWNER and raw['full_name'].lower() == full)
    require(raw['html_url'].lower() == 'https://github.com/' + full)
    stars = raw['stargazers_count']
    require(type(stars) is int and 0 <= stars < 2**53)
    require(type(raw['fork']) is bool and type(raw['archived']) is bool)
    updated = raw['updated_at']
    require(isinstance(updated, str) and re.fullmatch(
        r'\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ', updated))
    datetime.strptime(updated, '%Y-%m-%dT%H:%M:%SZ')
    terms = raw.get('topics', [])
    require(isinstance(terms, list) and len(terms) <= 30)
    topics = [clean(term, 70) for term in terms]
    require(all(term.strip() for term in topics))
    license_id = (raw.get('license') or {}).get('spdx_id')
    if license_id == 'NOASSERTION':
        license_id = None
    return dict(name=name, description=clean(raw.get('description'), 1024),
                language=clean(raw.get('language'), 60) or None, topics=topics,
                stars=stars, updated_at=updated, fork=raw['fork'],
                archived=raw['archived'], license=clean(license_id, 64) or None)


def build(fetch=get):
    total = fetch(BASE)['public_repos']
    require(type(total) is int and 0 < total <= MAXIMUM)
    projects = {}
    for page in range(1, total // 100 + 2):
        endpoint = (f'{BASE}/repos?per_page=100&type=owner&page={page}'
                    '&sort=full_name&direction=asc')
        rows = fetch(endpoint)
        require(isinstance(rows, list) and len(rows) == min(100, total - len(projects)))
        for row in rows:
            p = project(row)
            key = p['name'].lower()
            require(key not in projects)
            projects[key] = p
    require(len(projects) == total == fetch(BASE)['public_repos'])
    return dict(version=1, owner=OWNER,
                checked_at=datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ'),
                repositories=[projects[k] for k in sorted(projects)])


def save(output, snapshot):
    # A failed or concurrent run must never replace a previously reviewed file.
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        path = Path(temp) / 'catalog.json'
        with path.open('x', encoding='utf-8') as stream:
            json.dump(snapshot, stream, ensure_ascii=False, separators=(',', ':'))
            stream.write('\n')
            stream.flush()
            os.fsync(stream.fileno())
        os.link(path, output)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path, help='fresh JSON path in an existing directory')
    dest = parser.parse_args().output
    if os.path.lexists(dest):
        parser.error("Choose an unused output path")
    feed = build()
    save(dest, feed)
    print(len(feed['repositories']), 'public projects checked', feed['checked_at'])
