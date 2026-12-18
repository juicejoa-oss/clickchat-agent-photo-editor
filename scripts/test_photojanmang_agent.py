#!/usr/bin/env python3
"""photojanmang-agent.py 그래프 생성 테스트 (ComfyUI 없이 돈다)."""
import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "photojanmang_agent", Path(__file__).with_name("photojanmang-agent.py"))
agent = importlib.util.module_from_spec(spec)
spec.loader.exec_module(agent)


def nodes(graph, class_type):
    return [n for n in graph.values() if n["class_type"] == class_type]


def lora_names(graph):
    return [n["inputs"]["lora_name"] for n in nodes(graph, "LoraLoader")]


class GraphSettingsTest(unittest.TestCase):
    def assert_no_dangling(self, graph):
        for node in graph.values():
            for value in node["inputs"].values():
                if isinstance(value, list) and len(value) == 2:
                    self.assertIn(value[0], graph)

    def test_ideogram_dmd_and_skin_together_with_scheduler(self):
        graph = agent.ideogram_graph("p", "i.png", 1, steps=2, sampler="dpmpp_2m",
                                     scheduler="beta", dmd=True, skin=True)
        names = lora_names(graph)
        self.assertIn(agent.MODELS["ideogram_dmd_lora"], names)
        self.assertIn(agent.MODELS["ideogram_skin_lora"], names)
        scheduler = nodes(graph, "BasicScheduler")[0]["inputs"]
        self.assertEqual((scheduler["scheduler"], scheduler["steps"]), ("beta", 2))
        self.assertEqual(nodes(graph, "KSamplerSelect")[0]["inputs"]["sampler_name"],
                         "dpmpp_2m")
        self.assert_no_dangling(graph)

    def test_ideogram_default_scheduler_keeps_workflow_node(self):
        graph = agent.ideogram_graph("p", "i.png", 1, steps=12)
        self.assertEqual(nodes(graph, "Ideogram4Scheduler")[0]["inputs"]["steps"], 12)
        self.assert_no_dangling(graph)

    def test_minimax_fast_lora_is_minimax_file_at_two_steps(self):
        graph = agent.minimax_graph("p", "i.png", 1, steps=2, fast_lora=True)
        self.assertEqual(lora_names(graph), [agent.MODELS["minimax_fast_lora"]])
        scheduler = nodes(graph, "BasicScheduler")[0]["inputs"]
        self.assertEqual((scheduler["scheduler"], scheduler["steps"]), ("simple", 2))
        self.assert_no_dangling(graph)

    def test_minimax_default_keeps_manual_sigmas_path(self):
        graph = agent.minimax_graph("p", "i.png", 1)
        self.assertEqual(len(nodes(graph, "ManualSigmas")), 1)
        self.assertEqual(lora_names(graph), [])
        self.assert_no_dangling(graph)

    def test_minimax_scheduler_and_sampler_are_reflected(self):
        graph = agent.minimax_graph("p", "i.png", 1, steps=20, sampler="uni_pc",
                                    scheduler="karras")
        scheduler = nodes(graph, "BasicScheduler")[0]["inputs"]
        self.assertEqual((scheduler["scheduler"], scheduler["steps"]), ("karras", 20))
        self.assertEqual(nodes(graph, "KSamplerSelect")[0]["inputs"]["sampler_name"],
                         "uni_pc")
        self.assert_no_dangling(graph)

    def test_outpaint_graph_builds(self):
        graph = agent.outpaint_graph("p", "c.png", "m.png", 1, steps=2, dmd=True)
        self.assertIn(agent.MODELS["ideogram_dmd_lora"], lora_names(graph))
        self.assert_no_dangling(graph)


if __name__ == "__main__":
    unittest.main()
