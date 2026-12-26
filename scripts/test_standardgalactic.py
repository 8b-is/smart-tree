"""Offline coverage for the public Hub catalog. No account or GitHub access."""
import importlib.util
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

spec = importlib.util.spec_from_file_location(
    'standardgalactic', Path(__file__).with_name('standardgalactic.py'))
catalog = importlib.util.module_from_spec(spec)
spec.loader.exec_module(catalog)


def repo(name='DarkMatter', **extra):
    full = catalog.OWNER + '/' + name
    return {**dict(name=name, full_name=full, html_url='https://github.com/' + full,
                   owner={'login': catalog.OWNER}, visibility='public', private=False,
                   stargazers_count=1, fork=False, archived=False,
                   updated_at='2026-01-01T00:00:00Z'), **extra}


def replies(*responses):
    it = iter(responses)
    return lambda endpoint: next(it)


class CatalogTests(unittest.TestCase):
    def test_visibility(self):
        for row in (repo(private=True), repo(private=0), repo(visibility='internal'),
                    repo(visibility=None), repo(owner={'login': 'foreign'}),
                    repo(full_name='other/same'), repo(html_url='https://example.org')):
            with self.assertRaises(ValueError):
                catalog.project(row)

    def test_names_and_invalid_dates(self):
        for row in (repo('..'), repo('one/two'), repo('a?#'), repo('x' * 101),
                    repo(updated_at='2026-02-29T00:00:00Z'), repo(topics=['']),
                    repo(stargazers_count=True), repo(fork='false')):
            with self.assertRaises(ValueError):
                catalog.project(row)

    def test_allowlist(self):
        row = catalog.project(repo(description='Δ\n 𝟠\u202e', topics=['x'], contacts='drop',
                                   source='drop', license={'spdx_id': 'NOASSERTION'}))
        self.assertEqual(set(row), {'name', 'description', 'topics', 'language', 'stars',
                                    'updated_at', 'fork', 'archived', 'license'})
        self.assertEqual(row['description'], 'Δ 𝟠')
        self.assertIsNone(row['license'])

    def test_full_page_and_empty_last(self):
        rows = [repo(f'repo-{i:03d}') for i in reversed(range(100))]
        counts = {'public_repos': 100}
        feed = catalog.build(replies(counts, rows, [], counts))
        self.assertEqual(len(feed['repositories']), 100)
        self.assertEqual(feed['repositories'][0]['name'], 'repo-000')

    def test_churn_duplicate_incomplete(self):
        counts = {'public_repos': 2}
        for response in ([counts, [repo()]], [counts, [repo(), repo('darkmatter')]],
                         [counts, [repo(), repo('a')], {'public_repos': 3}]):
            with self.assertRaises(ValueError):
                catalog.build(replies(*response))

    def test_existing_output_is_preserved(self):
        with TemporaryDirectory() as d:
            output = Path(d) / 'snapshot.json'
            catalog.save(output, {'ok': True})
            with self.assertRaises(FileExistsError):
                catalog.save(output, {})
            self.assertEqual(json.loads(output.read_text()), {'ok': True})

    def test_shipped_catalog(self):
        root = Path(__file__).resolve().parents[1]
        feed = json.loads((root / 'src/hub/web/standardgalactic/catalog.json').read_bytes())
        self.assertEqual(set(feed), {'version', 'owner', 'checked_at', 'repositories'})
        self.assertEqual((feed['version'], feed['owner']), (1, catalog.OWNER))
        rows = feed['repositories']
        self.assertTrue(0 < len(rows) <= catalog.MAXIMUM)
        names = [r['name'].lower() for r in rows]
        self.assertEqual(names, sorted(set(names)))
        for r in rows:
            self.assertEqual(r, catalog.project(repo(
                r['name'], description=r['description'], topics=r['topics'],
                language=r['language'], license={'spdx_id': r['license']},
                stargazers_count=r['stars'], updated_at=r['updated_at'],
                fork=r['fork'], archived=r['archived'])))


if __name__ == '__main__':
    unittest.main()
