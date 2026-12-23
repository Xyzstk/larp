"""Synthetic tests for the Windows PDH GPU sampler."""

from __future__ import annotations

import ctypes
import json
import sys
import tempfile
import unittest
from ctypes import wintypes
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from sample_gpu import (
    GPU_DEDICATED_PATH,
    GPU_ENGINE_PATH,
    GPU_SHARED_PATH,
    PDH_CSTATUS_VALID_DATA,
    PDH_FMT_COUNTERVALUE_ITEM_W,
    PDH_FMT_DOUBLE,
    PDH_FMT_LARGE,
    PDH_MORE_DATA,
    WindowsGpuSampler,
    capture,
    parse_engine_instance,
    parse_memory_instance,
    summarize,
)

ENGINE_INSTANCE = (
    "pid_24560_luid_0x00000000_0x0000B2FB_phys_0_eng_0_engtype_3D"
)
OTHER_ENGINE_INSTANCE = (
    "pid_24561_luid_0x00000000_0x0000B2FB_phys_0_eng_0_engtype_3D"
)
MEMORY_INSTANCE = "pid_24560_luid_0x00000000_0x0000B2FB"
LUID = "0x00000000:0x0000b2fb"


class ParseInstanceTests(unittest.TestCase):
    def test_engine_instance_is_scoped_to_exact_pid_and_keeps_engine_identity(self):
        parsed = parse_engine_instance(ENGINE_INSTANCE, 24560)

        self.assertEqual(
            parsed,
            {
                "luid": LUID,
                "engine_type": "3D",
                "engine_index": 0,
            },
        )
        self.assertIsNone(parse_engine_instance(OTHER_ENGINE_INSTANCE, 24560))

    def test_memory_instance_is_scoped_to_pid(self):
        self.assertEqual(parse_memory_instance(MEMORY_INSTANCE, 24560), {"luid": LUID})
        self.assertIsNone(
            parse_memory_instance(MEMORY_INSTANCE.replace("24560", "24561"), 24560)
        )


class SummaryTests(unittest.TestCase):
    def test_summary_aggregates_each_engine_and_preserves_missing_values(self):
        rows = [
            {
                "pdh_collection_status": None,
                "pdh_array_errors": [],
                "engines": [
                    {
                        "luid": LUID,
                        "engine_type": "3D",
                        "engine_index": 0,
                        "utilization_percent": 20.0,
                    }
                ],
                "memory": [
                    {
                        "luid": LUID,
                        "dedicated_bytes": 1000,
                        "shared_bytes": 200,
                    }
                ],
            },
            {
                "pdh_collection_status": None,
                "pdh_array_errors": [],
                "engines": [
                    {
                        "luid": LUID,
                        "engine_type": "3D",
                        "engine_index": 0,
                        "utilization_percent": 50.0,
                    }
                ],
                "memory": [
                    {
                        "luid": LUID,
                        "dedicated_bytes": 2000,
                        "shared_bytes": None,
                    }
                ],
            },
            {
                "pdh_collection_status": "0x800007D5",
                "pdh_array_errors": [{"kind": "engine"}],
                "engines": [
                    {
                        "luid": LUID,
                        "engine_type": "3D",
                        "engine_index": 0,
                        "utilization_percent": None,
                    }
                ],
                "memory": [
                    {
                        "luid": LUID,
                        "dedicated_bytes": None,
                        "shared_bytes": None,
                    }
                ],
            },
        ]

        result = summarize(rows)

        self.assertEqual(result["samples"], 3)
        self.assertEqual(result["pdh_collection_errors"], 1)
        self.assertEqual(result["pdh_array_errors"], 1)
        self.assertEqual(
            result["engine_utilization"],
            [
                {
                    "luid": LUID,
                    "engine_type": "3D",
                    "engine_index": 0,
                    "valid_samples": 2,
                    "average_utilization_percent": 35.0,
                    "peak_utilization_percent": 50.0,
                }
            ],
        )
        self.assertEqual(
            result["process_memory"],
            [
                {
                    "luid": LUID,
                    "valid_dedicated_samples": 2,
                    "peak_dedicated_bytes": 2000,
                    "valid_shared_samples": 1,
                    "peak_shared_bytes": 200,
                }
            ],
        )

    def test_missing_values_are_not_reported_as_zero(self):
        result = summarize(
            [
                {
                    "pdh_collection_status": None,
                    "pdh_array_errors": [],
                    "engines": [
                        {
                            "luid": LUID,
                            "engine_type": "3D",
                            "engine_index": 0,
                            "utilization_percent": None,
                        }
                    ],
                    "memory": [
                        {
                            "luid": LUID,
                            "dedicated_bytes": None,
                            "shared_bytes": None,
                        }
                    ],
                }
            ]
        )

        self.assertIsNone(
            result["engine_utilization"][0]["average_utilization_percent"]
        )
        self.assertIsNone(result["engine_utilization"][0]["peak_utilization_percent"])
        self.assertIsNone(result["process_memory"][0]["peak_dedicated_bytes"])
        self.assertIsNone(result["process_memory"][0]["peak_shared_bytes"])

    def test_empty_capture_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "at least one"):
            summarize([])


class WindowsSamplerTests(unittest.TestCase):
    def _fake_pdh(self, invalid_handles=()):
        arrays = {
            10: [
                (ENGINE_INSTANCE, 50.0),
                (OTHER_ENGINE_INSTANCE, 80.0),
            ],
            11: [(MEMORY_INSTANCE, 11000)],
            12: [(MEMORY_INSTANCE, 12000)],
        }
        added = []
        name_buffers = []
        pdh = Mock()

        def open_query(_source, _userdata, query_ptr):
            ctypes.cast(
                query_ptr, ctypes.POINTER(wintypes.HANDLE)
            ).contents.value = 1
            return 0

        def add_counter(_query, path, _userdata, counter_ptr):
            handle = len(added) + 10
            ctypes.cast(
                counter_ptr, ctypes.POINTER(wintypes.HANDLE)
            ).contents.value = handle
            added.append((handle, path))
            return 0

        def get_array(counter, value_format, size_ptr, count_ptr, item_buffer):
            handle = counter.value
            values = arrays[handle]
            required = ctypes.sizeof(PDH_FMT_COUNTERVALUE_ITEM_W) * len(values)
            size = ctypes.cast(
                size_ptr, ctypes.POINTER(wintypes.DWORD)
            ).contents
            count = ctypes.cast(
                count_ptr, ctypes.POINTER(wintypes.DWORD)
            ).contents
            if item_buffer is None:
                size.value = required
                count.value = len(values)
                return PDH_MORE_DATA
            if size.value < required:
                size.value = required
                count.value = len(values)
                return PDH_MORE_DATA

            items = ctypes.cast(
                item_buffer, ctypes.POINTER(PDH_FMT_COUNTERVALUE_ITEM_W)
            )
            for index, (name, number) in enumerate(values):
                name_buffer = ctypes.create_unicode_buffer(name)
                name_buffers.append(name_buffer)
                items[index].szName = ctypes.cast(name_buffer, wintypes.LPWSTR)
                items[index].FmtValue.CStatus = (
                    0xC0000BC6 if handle in invalid_handles else PDH_CSTATUS_VALID_DATA
                )
                if value_format == PDH_FMT_DOUBLE:
                    items[index].FmtValue.Value.doubleValue = float(number)
                else:
                    items[index].FmtValue.Value.largeValue = int(number)
            size.value = required
            count.value = len(values)
            return 0

        pdh.PdhOpenQueryW = Mock(side_effect=open_query)
        pdh.PdhAddEnglishCounterW = Mock(side_effect=add_counter)
        pdh.PdhCollectQueryData = Mock(return_value=0)
        pdh.PdhGetFormattedCounterArrayW = Mock(side_effect=get_array)
        pdh.PdhCloseQuery = Mock(return_value=0)
        return pdh, added, name_buffers

    def test_pdh_sampler_filters_pid_skips_first_engine_rate_sample_and_reads_memory(
        self,
    ):
        pdh, added, name_buffers = self._fake_pdh()

        with (
            patch("sample_gpu.ctypes.WinDLL", return_value=pdh, create=True),
            patch("sample_gpu.sys.platform", "win32"),
        ):
            sampler = WindowsGpuSampler(24560)
            try:
                self.assertEqual(
                    [path for _handle, path in added],
                    [GPU_ENGINE_PATH, GPU_DEDICATED_PATH, GPU_SHARED_PATH],
                )
                first = sampler.sample()
                self.assertEqual(len(first["engines"]), 1)
                self.assertIsNone(first["engines"][0]["utilization_percent"])
                self.assertEqual(first["memory"][0]["dedicated_bytes"], 11000)
                self.assertEqual(first["memory"][0]["shared_bytes"], 12000)

                second = sampler.sample()
                self.assertEqual(second["engines"][0]["utilization_percent"], 50.0)
                self.assertIsNone(second["pdh_collection_status"])
                self.assertEqual(second["pdh_array_errors"], [])
                self.assertTrue(name_buffers)
            finally:
                sampler.close()

        pdh.PdhCloseQuery.assert_called_once()

    def test_invalid_pdh_values_remain_null(self):
        pdh, _added, _name_buffers = self._fake_pdh(invalid_handles={10, 11})

        with (
            patch("sample_gpu.ctypes.WinDLL", return_value=pdh, create=True),
            patch("sample_gpu.sys.platform", "win32"),
        ):
            sampler = WindowsGpuSampler(24560)
            try:
                sampler.sample()
                second = sampler.sample()
            finally:
                sampler.close()

        self.assertIsNone(second["engines"][0]["utilization_percent"])
        self.assertIsNone(second["memory"][0]["dedicated_bytes"])
        self.assertEqual(second["memory"][0]["shared_bytes"], 12000)

    def test_non_windows_platform_is_rejected(self):
        with patch("sample_gpu.sys.platform", "linux"):
            with self.assertRaisesRegex(OSError, "requires Windows"):
                WindowsGpuSampler(24560)


class CaptureTests(unittest.TestCase):
    def test_capture_writes_jsonl_and_summary(self):
        row = {
            "timestamp_utc": "2026-12-22T00:00:00Z",
            "pid": 123,
            "pdh_collection_status": None,
            "pdh_array_errors": [],
            "engines": [
                {
                    "luid": LUID,
                    "engine_type": "3D",
                    "engine_index": 0,
                    "utilization_percent": 42.5,
                }
            ],
            "memory": [
                {
                    "luid": LUID,
                    "dedicated_bytes": 1024,
                    "shared_bytes": 256,
                }
            ],
        }

        class FakeSampler:
            available_counters = [
                {"kind": "engine", "memory_kind": None}
            ]
            counter_errors = []

            def __init__(self, _pid):
                pass

            def __enter__(self):
                return self

            def __exit__(self, *_exc):
                pass

            def sample(self):
                return row

        with tempfile.TemporaryDirectory(prefix="larp-gpu-test-") as temp_dir:
            output = Path(temp_dir) / "run.gpu.jsonl"
            with patch("sample_gpu.WindowsGpuSampler", FakeSampler):
                rows, summary = capture(123, 0.01, 5, output)

            summary_path = output.with_name("run.gpu.summary.json")
            records = [
                json.loads(line)
                for line in output.read_text(encoding="utf-8").splitlines()
            ]
            saved_summary = json.loads(summary_path.read_text(encoding="utf-8"))

        self.assertGreaterEqual(len(rows), 1)
        self.assertEqual(len(records), len(rows))
        self.assertEqual(records[0]["pid"], 123)
        self.assertEqual(summary["schema"], "larp-gpu-telemetry@1")
        self.assertEqual(
            saved_summary["metrics"]["engine_utilization"][0][
                "peak_utilization_percent"
            ],
            42.5,
        )


if __name__ == "__main__":
    unittest.main()
