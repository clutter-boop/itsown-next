"""Reference check for the 32-lane V-buffer binning change, without a D3D12 GPU."""

import random
import unittest


NO_BIN = 65535


def waterfall(bins, active):
    pending = [lane for lane in range(32) if active & (1 << lane)]
    adds = []
    while pending:
        first = pending[0]
        bin_id = bins[first]
        matches = [lane for lane in pending if bins[lane] == bin_id]
        if bin_id != NO_BIN:
            adds.append((first, bin_id, len(matches)))
        pending = [lane for lane in pending if bins[lane] != bin_id]
    return adds


def wave_match(bins, active):
    adds = []
    for lane, bin_id in enumerate(bins):
        if not active & (1 << lane):
            continue
        peers = active & sum(1 << other for other, other_bin in enumerate(bins) if other_bin == bin_id)
        if bin_id != NO_BIN and (1 << lane) == peers & -peers:
            adds.append((lane, bin_id, peers.bit_count()))
    return adds


class RtVbufferBinsTest(unittest.TestCase):
    def test_wave_match_preserves_atomic_leader_bin_and_count(self):
        cases = [
            ([NO_BIN] * 32, 0xFFFFFFFF),
            ([1] * 32, 0xFFFFFFFF),
            (list(range(32)), 0xFFFFFFFF),
            ([NO_BIN, 2, 2, 1] * 8, 0x8000ABFE),
            ([2] * 32, 1 << 31),
            ([2] * 32, 0),
        ]
        rng = random.Random(0)
        for count in (2, 4, 8, 16, 32):
            for _ in range(32):
                cases.append(([rng.choice([NO_BIN, *range(count)]) for _ in range(32)], rng.getrandbits(32)))
        for bins, active in cases:
            with self.subTest(bins=bins, active=active):
                self.assertEqual(waterfall(bins, active), wave_match(bins, active))
