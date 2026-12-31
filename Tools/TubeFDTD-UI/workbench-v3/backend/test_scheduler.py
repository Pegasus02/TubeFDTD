"""Offline scheduling checks. These tests must never invoke Slurm."""
import unittest
from unittest.mock import patch

import scheduler


class CandidateTests(unittest.TestCase):
    def resources(self, nodes):
        with patch.object(scheduler, "_quota", return_value=("test", 4)), \
                patch.object(scheduler, "_queue", return_value=(0, [])), \
                patch.object(scheduler, "_nodes", return_value=nodes), \
                patch.object(scheduler.os, "access", return_value=True):
            return scheduler.capabilities()

    def test_four_gpu_selection_precedes_display_limit(self):
        first = [dict(node=f"n{i}", cards=1, cpus=4, free_mib=45000) for i in range(8)]
        last = dict(node="n8", cards=4, cpus=4, free_mib=34000)
        caps = self.resources(first + [last])
        self.assertEqual(caps["candidates"], first)
        self.assertEqual(caps["nodes"], 9)
        self.assertEqual(caps["four_gpu_candidates"], [last])
        self.assertTrue(caps["reserved_gpu"] and caps["slurm_managed"])
        self.assertEqual(caps["scheduler"], "slurm")
        self.assertEqual(caps["account"], "test")

    def test_cards_cpu_and_memory_must_fit_on_one_node(self):
        nodes = [dict(node=f"n{i}", cards=1, cpus=8, free_mib=50000) for i in range(4)]
        nodes += [dict(node="n4", cards=4, cpus=3, free_mib=50000),
                  dict(node="n5", cards=4, cpus=4, free_mib=33999)]
        caps = self.resources(nodes)
        self.assertTrue(caps["available"])
        self.assertEqual(caps["four_gpu_candidates"], [])


if __name__ == "__main__":
    unittest.main()
