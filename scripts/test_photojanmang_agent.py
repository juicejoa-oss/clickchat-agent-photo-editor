#!/usr/bin/env python3
"""photojanmang-agent.py 그래프 생성 테스트 (ComfyUI 없이 돈다)."""
import base64
import contextlib
import importlib.util
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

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


class CharacterSheetTest(unittest.TestCase):
    def assert_no_dangling(self, graph):
        for node in graph.values():
            for value in node["inputs"].values():
                if isinstance(value, list) and len(value) == 2:
                    self.assertIn(value[0], graph)

    def test_sheet_sizes_match_workflow_formula(self):
        self.assertEqual(agent.character_sheet_size(4, "regular"), (2688, 1472))
        self.assertEqual(agent.character_sheet_size(8, "regular"), (3840, 2112))
        self.assertEqual(agent.character_sheet_size(16, "regular"), (5504, 3040))
        # Short/Tall은 비율만 바꾼 같은 계산식이다.
        short = agent.character_sheet_size(16, "short")
        tall = agent.character_sheet_size(16, "tall")
        self.assertLess(short[1] / short[0], 3040 / 5504)
        self.assertGreater(tall[1] / tall[0], 3040 / 5504)

    def test_sheet_prompt_details_twice_and_views_in_order(self):
        prompt = agent.character_sheet_prompt("", "blue jeans and white sneakers.", True)
        self.assertEqual(prompt.count("blue jeans and white sneakers"), 2)
        self.assertIn("one plain white backdrop", prompt)
        self.assertIn("exactly 90 degrees", prompt)
        self.assertIn("the face is not", prompt)
        self.assertIn("head to toe", prompt)
        self.assertLess(prompt.index("straight from the front"),
                        prompt.index("three-quarter"))
        self.assertLess(prompt.index("three-quarter"),
                        prompt.index("strict side profile"))
        self.assertLess(prompt.index("strict side profile"),
                        prompt.index("straight from behind"))

    def test_sheet_prompt_without_details_drops_both_sentences(self):
        prompt = agent.character_sheet_prompt("a neon city street at night", "")
        self.assertNotIn("details:", prompt)
        self.assertIn("a neon city street at night", prompt)
        self.assertIn("framed the same way", prompt)

    def test_character_graph_defaults(self):
        graph = agent.character_sheet_graph("i.png", 7)
        cond = nodes(graph, "MiniMaxH3ImageConditioning")[0]["inputs"]
        self.assertEqual((cond["width"], cond["height"]), (5504, 3040))
        self.assertIn("images.image_1", cond)
        self.assertEqual(nodes(graph, "ManualSigmas")[0]["inputs"]["sigmas"],
                         agent.CHARACTER_SIGMAS)
        self.assertEqual(nodes(graph, "KSamplerSelect")[0]["inputs"]["sampler_name"],
                         "euler")
        self.assertEqual(nodes(graph, "VAELoader")[0]["inputs"]["vae_name"],
                         "minimax_h3_image_vae_fp16.safetensors")
        resize = [n for n in nodes(graph, "ResizeImageMaskNode")
                  if n["inputs"].get("resize_type") == "scale total pixels"][0]
        self.assertEqual(resize["inputs"]["resize_type.megapixels"], 1.0)
        self.assertEqual(resize["inputs"]["scale_method"], "lanczos")
        self.assertEqual(lora_names(graph), [])
        self.assert_no_dangling(graph)

    def test_character_graph_fast_and_w4a8(self):
        graph = agent.character_sheet_graph("i.png", 7, fast_lora=True,
                                            text_encoder="w4a8")
        self.assertEqual(nodes(graph, "ManualSigmas")[0]["inputs"]["sigmas"],
                         agent.CHARACTER_FAST_SIGMAS)
        self.assertEqual(lora_names(graph), [agent.MODELS["minimax_fast_lora"]])
        self.assertEqual(nodes(graph, "CLIPLoader")[0]["inputs"]["clip_name"],
                         r"minimax\qwen3vl_32b_minimax_h3-w4a8_convrot.safetensors")
        self.assert_no_dangling(graph)

    def test_character_graph_closeups_and_expressions(self):
        graph = agent.character_sheet_graph(
            "i.png", 7, size_mp=4, close_ups=True, expressions=True,
            expression_texts=["calm", "smile", "surprised", "annoyed"])
        conds = nodes(graph, "MiniMaxH3ImageConditioning")
        self.assertEqual(len(conds), 2)
        close = [c["inputs"] for c in conds if "images.image_2" in c["inputs"]][0]
        self.assertEqual(close["width"], 2688)
        self.assertEqual(close["height"], round(2688 / 4 / 32) * 32)
        for word in ("calm", "smile", "surprised", "annoyed"):
            self.assertIn(word, close["prompt"])
        stitch = nodes(graph, "ImageStitch")[0]["inputs"]
        self.assertEqual(stitch["direction"], "down")
        self.assert_no_dangling(graph)

    def test_agent_image_job_is_refused_by_comfy_script(self):
        # Agent image 작업은 Comfy 스크립트가 몰래 처리하면 안 된다.
        with self.assertRaises(agent.JobError) as caught:
            agent.process_one(
                Path("."), Path("inbox/mark-1"),
                {"id": "mark-1", "imageBackend": "agent"},
                "make it", "label", 1, None)
        self.assertIn("Agent image", str(caught.exception))

    def make_mark(self, exchange, job_id, state="marked", created=1,
                  document="a.png", kind=None):
        job_dir = exchange / "inbox" / job_id
        job_dir.mkdir(parents=True)
        (job_dir / "input.png").write_bytes(b"\x89PNG")
        (job_dir / "mask.png").write_bytes(b"\x89PNG")
        meta = {"id": job_id, "state": state, "attempt": 1,
                "documentName": document, "createdAtMs": created,
                "bounds": [0, 0, 10, 10]}
        if kind:
            meta["kind"] = kind
        (job_dir / "job.json").write_text(json.dumps(meta))
        return job_dir, meta

    def test_claim_only_queues_marked_and_retry_jobs(self):
        # 지시를 받은 순간 claim하면 편집기 파란 체크가 풀린다.
        # 재처리(imported) 지시도 queued로 바뀌어 대기열에 보인다.
        with tempfile.TemporaryDirectory() as tmp:
            exchange = Path(tmp)
            for job_id, state in (("mark-1", "marked"), ("mark-2", "imported")):
                job_dir, meta = self.make_mark(exchange, job_id, state)
                out = agent.claim_only(exchange, job_dir, meta,
                                       instruction="do it", label="작업")
                self.assertEqual(out["state"], "queued")
                job = json.loads((job_dir / "job.json").read_text())
                self.assertEqual(job["state"], "queued")
                self.assertEqual(job["instruction"], "do it")
                for status_path in (job_dir / "status.json",
                                    exchange / "output" / job_id / "status.json"):
                    status = json.loads(status_path.read_text())
                    self.assertEqual(status["state"], "queued")
                    self.assertIn("Claimed by", status["message"])

    def test_instruction_queue_keeps_order_and_never_replaces(self):
        # 지시를 겹쳐 받아도 앞 지시가 사라지지 않고 순서대로 남는다.
        with tempfile.TemporaryDirectory() as tmp:
            exchange = Path(tmp)
            first_dir, first = self.make_mark(exchange, "mark-1", created=1)
            second_dir, second = self.make_mark(exchange, "mark-2", created=2)
            agent.claim_only(exchange, first_dir, first,
                             instruction="gold text", label="금빛 글씨")
            agent.claim_only(exchange, second_dir, second,
                             instruction="change shirt", label="티셔츠 교체")
            entries = agent.queued_entries(exchange)
            self.assertEqual([e["instruction"] for e in entries],
                             ["gold text", "change shirt"])
            self.assertEqual([e["jobId"] for e in entries],
                             ["mark-1", "mark-2"])
            # 같은 지시 재claim은 중복 항목을 만들지 않는다.
            agent.claim_only(exchange, first_dir, first,
                             instruction="gold text", label="금빛 글씨")
            self.assertEqual(len(agent.queued_entries(exchange)), 2)

    def test_claim_selects_latest_mark_not_stale_one(self):
        with tempfile.TemporaryDirectory() as tmp:
            exchange = Path(tmp)
            self.make_mark(exchange, "mark-old", created=1)
            self.make_mark(exchange, "mark-new", created=2, document="b.png")
            jobs = agent.list_jobs(exchange)
            selected = agent.select_latest(jobs, ("marked", "queued"))
            self.assertEqual(selected[0][1]["id"], "mark-new")
            selected = agent.select_latest(jobs, ("marked", "queued"),
                                           document="a.png")
            self.assertEqual(selected[0][1]["id"], "mark-old")

    def test_claim_guard_refuses_old_and_character_sheet_marks(self):
        # 2026-12-20 실기: 새 지목 없이 온 텍스트 지시가 하루 넘은
        # character_sheet 잔재를 집어 잘못된 생성이 시작됐다.
        with tempfile.TemporaryDirectory() as tmp:
            exchange = Path(tmp)
            now = agent.now_ms()
            day = 24 * 60 * 60 * 1000
            self.make_mark(exchange, "mark-old", created=now - day - 1000)
            self.make_mark(exchange, "mark-sheet", created=now - 1000,
                           kind="character_sheet")
            jobs = agent.list_jobs(exchange)
            # 기본 claim: 옛 지목도 캐릭터시트도 집지 않는다.
            self.assertEqual(
                agent.select_latest(jobs, ("marked", "queued"),
                                    max_age_ms=agent.CLAIM_MAX_MARK_AGE_MS,
                                    now=now),
                [])
            # --kind character_sheet를 명시하면 캐릭터시트를 집는다.
            selected = agent.select_latest(
                jobs, ("marked", "queued"), kind="character_sheet",
                max_age_ms=agent.CLAIM_MAX_MARK_AGE_MS, now=now)
            self.assertEqual(selected[0][1]["id"], "mark-sheet")
            # 새 일반 지목이 생기면 그걸 집는다.
            self.make_mark(exchange, "mark-new", created=now)
            jobs = agent.list_jobs(exchange)
            selected = agent.select_latest(
                jobs, ("marked", "queued"),
                max_age_ms=agent.CLAIM_MAX_MARK_AGE_MS, now=now)
            self.assertEqual(selected[0][1]["id"], "mark-new")
            # 문서 필터가 안 맞으면 집지 않는다.
            self.assertEqual(
                agent.select_latest(jobs, ("marked", "queued"),
                                    document="other.png",
                                    max_age_ms=agent.CLAIM_MAX_MARK_AGE_MS,
                                    now=now),
                [])

    def test_claim_guard_queued_mark_only_for_same_instruction(self):
        # 처리 중인 지목을 새 지목 없는 다른 지시가 덮으면 안 된다.
        with tempfile.TemporaryDirectory() as tmp:
            exchange = Path(tmp)
            now = agent.now_ms()
            job_dir, meta = self.make_mark(exchange, "mark-1", created=now)
            agent.claim_only(exchange, job_dir, meta,
                             instruction="change outfit", label="의상 변경")
            jobs = agent.list_jobs(exchange)
            self.assertEqual(
                agent.select_latest(jobs, ("marked", "queued"),
                                    max_age_ms=agent.CLAIM_MAX_MARK_AGE_MS,
                                    now=now, instruction="add text"),
                [])
            selected = agent.select_latest(
                jobs, ("marked", "queued"),
                max_age_ms=agent.CLAIM_MAX_MARK_AGE_MS, now=now,
                instruction="change outfit")
            self.assertEqual(selected[0][1]["id"], "mark-1")

    def run_main(self, argv):
        out = io.StringIO()
        with mock.patch.object(sys, "argv", argv), \
                contextlib.redirect_stdout(out):
            code = agent.main()
        return code, out.getvalue()

    def test_claim_without_new_mark_fails_without_queue_entry(self):
        with tempfile.TemporaryDirectory() as tmp:
            exchange = Path(tmp)
            now = agent.now_ms()
            day = 24 * 60 * 60 * 1000
            self.make_mark(exchange, "mark-sheet", created=now - day - 1000,
                           kind="character_sheet")
            code, out = self.run_main(
                ["photojanmang-agent.py", "--exchange", str(exchange),
                 "--claim", "--prompt", "add text", "--label", "글씨"])
            self.assertEqual(code, 1)
            result = json.loads(out.strip())
            self.assertEqual(result["errorCode"], "no_new_mark")
            # 큐에 실패 항목이 남지 않는다.
            self.assertFalse((exchange / agent.QUEUE_FILE).exists())
            job = json.loads((exchange / "inbox" / "mark-sheet"
                              / "job.json").read_text())
            self.assertEqual(job["state"], "marked")

    def test_claim_b64_keeps_korean_prompt_and_label(self):
        # SSH 명령줄에서 한국어가 깨지지 않게 base64로 넘긴다.
        with tempfile.TemporaryDirectory() as tmp:
            exchange = Path(tmp)
            self.make_mark(exchange, "mark-1", created=agent.now_ms())
            prompt = 'Add the exact Korean text "야호!" in yellow letters'
            label = "야호 노란 글씨"
            code, out = self.run_main(
                ["photojanmang-agent.py", "--exchange", str(exchange),
                 "--claim",
                 "--prompt-b64",
                 base64.b64encode(prompt.encode()).decode(),
                 "--label-b64",
                 base64.b64encode(label.encode()).decode()])
            self.assertEqual(code, 0, out)
            entries = agent.queued_entries(exchange)
            self.assertEqual(len(entries), 1)
            self.assertEqual(entries[0]["instruction"], prompt)
            self.assertEqual(entries[0]["label"], label)
            # 큐 파일 자체에도 한국어가 온전히 기록된다.
            raw = (exchange / agent.QUEUE_FILE).read_text(encoding="utf-8")
            self.assertIn("야호!", raw)
            self.assertIn(label, raw)

    def test_hand_made_mark_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            exchange = Path(tmp)
            job_dir = exchange / "inbox" / "mark-1-text3"
            job_dir.mkdir(parents=True)
            meta = {"id": "mark-1-text3", "state": "marked"}
            with self.assertRaises(agent.JobError):
                agent.claim_only(exchange, job_dir, meta,
                                 instruction="text", label="글씨")

    def test_speech_prompt_respects_negation(self):
        meta = {"bounds": [0, 0, 100, 100],
                "documentBounds": [0, 0, 200, 200]}
        negated = agent.speech_prompt(
            "포토잔망 최고 글씨를 넣어라. 말풍선을 그리지 마라.", meta)
        self.assertNotIn("Draw one clean comic speech bubble", negated)
        wanted = agent.speech_prompt("말풍선 안에 안녕이라고 써라", meta)
        self.assertIn("Draw one clean comic speech bubble", wanted)

    def test_layer_name_is_short(self):
        self.assertLessEqual(
            len(agent.layer_name("Edit only the marked outfit area " * 4)),
            24)
        self.assertEqual(agent.layer_name("prompt", "의상 교체"), "의상 교체")

    def test_minimax_text_encoder_selection(self):
        self.assertEqual(agent.minimax_clip_name("int8"),
                         "qwen3vl_32b_minimax_h3_int8_convrot.safetensors")
        self.assertEqual(agent.minimax_clip_name("w4a8"),
                         r"minimax\qwen3vl_32b_minimax_h3-w4a8_convrot.safetensors")
        self.assertEqual(agent.minimax_clip_name("bogus"),
                         agent.minimax_clip_name("int8"))
        graph = agent.minimax_graph("p", "i.png", 1, text_encoder="w4a8")
        self.assertEqual(nodes(graph, "CLIPLoader")[0]["inputs"]["clip_name"],
                         r"minimax\qwen3vl_32b_minimax_h3-w4a8_convrot.safetensors")


if __name__ == "__main__":
    unittest.main()
