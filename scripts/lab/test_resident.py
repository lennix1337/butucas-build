"""The keys, the ledger and the request of `resident.py`. No card, no server."""
import os
import sys
import tempfile
import tomllib
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import resident  # noqa: E402


def put(folder, name, data):
    os.makedirs(folder, exist_ok=True)
    with open(os.path.join(folder, name), 'wb') as f:
        f.write(data)


class Keys(unittest.TestCase):
    def test_a_set_runs_as_it_was_named_whatever_is_written_to_it_after(self):
        with tempfile.TemporaryDirectory() as d:
            a, b, into = os.path.join(d, 'a'), os.path.join(d, '[b]'), os.path.join(d, 'snap')
            put(a, '01.dxil', b'one')
            put(b, '01.dxil', b'one')
            put(b, 'notes.txt', b'not a program')
            digest, copy = resident.snapshot(a, into)
            self.assertEqual(resident.snapshot(b, into), (digest, copy))
            put(a, '01.dxil', b'other')
            with open(os.path.join(copy, '01.dxil'), 'rb') as f:
                self.assertEqual(f.read(), b'one')
            self.assertNotEqual(resident.snapshot(a, into)[0], digest)
            put(d, 'x.exe', b'built')
            exe = resident.snapshot_exe(os.path.join(d, 'x.exe'), into)
            put(d, 'x.exe', b'rebuilt')
            with open(exe, 'rb') as f:
                self.assertEqual(f.read(), b'built')

    def test_a_key_is_of_all_that_changes_the_numbers(self):
        context = {'capture': 'c', 'replay': 'r', 'driver': 'd'}
        k = resident.key(context, 'p', 'aliascast+noind', [])
        self.assertEqual(k, resident.key(context, 'p', 'noind+aliascast+noind', []))
        for other in (resident.key(dict(context, driver='e'), 'p', 'aliascast+noind', []),
                      resident.key(context, 'q', 'aliascast+noind', []),
                      resident.key(context, 'p', 'aliascast', []),
                      resident.key(context, 'p', 'aliascast+noind', ['--no-barriers'])):
            self.assertNotEqual(k, other)


def run(when, loops, *sets):
    """A ledger entry: each set as (key, delta), the first the reference."""
    return {'when': when, 'loops': loops, 'name': 'trial ' + when, 'ref': sets[0][0],
            'sets': [{'key': k, 'label': 'fold-' + k, 'digest': 'd-' + k, 'delta': delta, 'settled': True} for k, delta in sets]}


class Ledger(unittest.TestCase):
    def test_only_one_run_that_holds_all_against_that_reference_answers(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, 'ledger.jsonl')
            resident.append(path, run('1', 12, ('player', 0), ('a', -0.4)))
            with open(path, 'ab') as f:
                f.write(b'{"torn')
            resident.append(path, run('2', 12, ('a', 0)))
            resident.append(path, run('3', 12, ('player', 0), ('b', 0.1)))
            resident.append(path, run('4', 8, ('player', 0), ('a', -0.2), ('b', 0.0)))
            ledger = resident.entries(path)
            self.assertEqual([e['when'] for e in ledger], ['1', '2', '3', '4'])
            found = lambda keys, loops: [e['when'] for e, _ in resident.lookup(ledger, keys, loops)]
            self.assertEqual(found(['player', 'a'], 8), ['1', '4'])
            self.assertEqual(found(['player', 'a'], 12), ['1'])
            self.assertEqual(found(['player', 'a', 'b'], 12), [], 'measured apart: not side by side')
            self.assertEqual(found(['a', 'player'], 8), [], 'against another reference')
            self.assertEqual(found(['player', 'a', 'a'], 8), [], 'a control needs both of its rows')
            self.assertEqual([s['delta'] for s in resident.history(ledger, 'player', 'a', 8)], [-0.4, -0.2])
            self.assertEqual(len(resident.history(ledger, 'player', None, 8)), 3)
            self.assertEqual(resident.history(ledger, 'player', 'player', 8), [], 'no control of the reference was run')
            self.assertEqual([e['when'] for e in resident.search(ledger, 'D-B')], ['3', '4'])

    def test_a_run_that_did_not_wait_for_the_driver_answers_nobody(self):
        entry = run('1', 12, ('player', 0), ('a', -0.4))
        del entry['sets'][1]['settled']
        self.assertEqual(resident.lookup([entry], ['player', 'a'], 8), [])
        self.assertEqual(resident.history([entry], 'player', 'a', 8), [])

    def test_what_is_no_measure_is_not_kept(self):
        row = lambda label, spread, swapped=4: {'label': label, 'q1': 21.0, 'q3': 21.0 + spread, 'swapped': swapped}
        sets = [row('player', 0.1), row('wide', 1.1), row('not-taken', 0.1, 0), row('good', 0.2)]
        self.assertEqual(resident.disturbed(sets), ['wide'])
        self.assertEqual([s['label'] for s in resident.keepable(sets)], ['player', 'good'])
        self.assertEqual(resident.keepable([row('player', 1.1), row('good', 0.2)]), [])

    def test_runs_that_disagree_on_the_textures_are_told_so(self):
        same, differ = {'differ': []}, {'differ': ['t', 'u']}
        first = dict(same, unconfirmed=True)
        self.assertEqual(resident.verdict([]), '-')
        self.assertEqual(resident.verdict([first]), 'same?')
        self.assertEqual(resident.verdict([first, differ]), '2 differ')
        self.assertEqual(resident.verdict([differ, same]), 'differ 1/2')


class Protocol(unittest.TestCase):
    def test_a_request_reads_back_as_it_was_written(self):
        arms = [('aliascast', ['--shaders', 'D:\\a "b"\\ç', '--timing', 'detailed']), ('', [])]
        said = tomllib.loads(resident.request('D:\\t', 12, 2, 'D:\\out\\x.txt', arms))
        self.assertEqual((said['ticket'], said['loops'], said['skip'], said['stamps']), ('D:\\t', 12, 2, 'D:\\out\\x.txt'))
        self.assertEqual([(a['words'], a['args']) for a in said['arm']], arms)

    def test_a_file_is_held_while_it_is_open(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, 'lock')
            f = open(path, 'w')
            self.assertTrue(resident.held(path))
            f.close()
            self.assertFalse(resident.held(path))
            self.assertFalse(os.path.exists(path))

    def test_only_what_varies_without_the_change_says_nothing(self):
        reference = {'a': ['1', '1'], 'b': ['2', '2'], 'c': ['3', '4'], 'd': ['6', '6']}
        got = resident.compare({'a': ['1', '1'], 'b': ['9', '9'], 'c': ['5', '5'], 'd': ['6', '7']}, reference)
        self.assertEqual(got, {'same': 1, 'differ': ['b', 'd'], 'unstable': ['d'], 'vary': 1})
        self.assertEqual(resident.compare({'b': ['9', '8']}, {'b': ['2', '2']}, {'b'}), {'same': 0, 'differ': [], 'unstable': [], 'vary': 1})

    def test_what_the_baseline_wrote_before_shows_what_varies(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, 'varies.json')
            self.assertEqual(resident.learn(path, 'player', {'a': ['1', '1'], 'b': ['2', '2']}), (set(), 0))
            self.assertEqual(resident.learn(path, 'player', {'a': ['1', '1'], 'b': ['3', '3']}), ({'b'}, 1))
            self.assertEqual(resident.learn(path, 'player', None), ({'b'}, 2), 'kept')
            self.assertEqual(resident.learn(path, 'new player', {'b': ['3', '3']}), (set(), 0), 'other programs, frame or build')


if __name__ == '__main__':
    unittest.main()
