import io
import json
import unittest

from qualification_report import comparisons, samples


def monitor():
    metrics = dict(xrplite_network_id=0, xrplite_peer_subnets=2,
                   xrplite_observer_quarantined=0, xrplite_pending_repairs=0,
                   xrplite_join_pending=0, xrplite_history_paused=0)
    for n in range(1, 4):
        yield dict(utc=1000+30*n, elapsed=30*n-29, through=n, coverage=f"1-{n}",
                   fresh=dict(seq=n, age=2), state="tracking",
                   metrics=dict(metrics, xrplite_bodies_through=n))
    yield dict(samples=3, unavailable=0, through=3, elapsed=90)


def log(rows):
    return io.StringIO("".join(json.dumps(r)+"\n" for r in rows))


def pair(n, parent, identity):
    return "".join(f"{n} {form} 8 {'a'*64} {identity*64} {parent*64}\n"
                   for form in ("binary", "expanded"))


class Campaign(unittest.TestCase):
    def test_continuity(self):
        self.assertEqual(samples(log(monitor()), 90)["samples"], 3)
        with self.assertRaises(ValueError):
            samples(log(monitor()))
        for field, value in [("state", "waiting_for_lists"), ("elapsed", 48),
                             ("through", 0), ("utc", 1500), ("coverage", "1-7")]:
            rows = list(monitor())
            rows[1][field] = value
            with self.assertRaises(ValueError):
                samples(log(rows), 90)
        with self.assertRaises(ValueError):
            samples(log(list(monitor())[:-1]), 90)

    def test_sequence(self):
        a, b = pair(2, "A", "B"), pair(3, "B", "C")
        self.assertEqual(comparisons(io.StringIO(a+b), 2)["ledgers"], 2)
        for tail in [a, pair(4, "B", "C"), pair(3, "D", "C"), b[:-1],
                     b.replace("expanded 8", "expanded 7"), b.splitlines(True)[0]]:
            with self.assertRaises(ValueError):
                comparisons(io.StringIO(a+tail), 2)
        with self.assertRaises(ValueError):
            comparisons(io.StringIO(a+b))


if __name__ == "__main__":
    unittest.main()
