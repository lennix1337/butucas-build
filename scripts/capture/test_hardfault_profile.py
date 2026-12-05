"""Offline checks for the short CPU/page-fault WPR profile (no elevation)."""

import unittest
import xml.etree.ElementTree as ET
from pathlib import Path


PROFILE = Path(__file__).with_name("cpu-hardfault.wprp")


def values(element, path):
    return {node.attrib["Value"] for node in element.findall(path)}


class HardFaultProfileTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = ET.parse(PROFILE).getroot()
        cls.defs = cls.root.find("Profiles")

    def test_kernel_captures_fault_and_wait_stacks(self):
        provider = self.defs.find("SystemProvider[@Id='Victory_HardFault_Cpu']")
        self.assertIsNotNone(provider)
        self.assertTrue(
            {"ProcessThread", "Loader", "SampledProfile", "CSwitch", "ReadyThread", "HardFaults"}
            <= values(provider, "Keywords/Keyword")
        )
        self.assertTrue(
            {"SampledProfile", "CSwitch", "ReadyThread", "HardFault"}
            <= values(provider, "Stacks/Stack")
        )

    def test_profile_references_and_optional_gpu(self):
        providers = {node.attrib["Id"]: node for node in self.defs.findall("EventProvider")}
        self.assertEqual(providers["Victory_HardFault_Dxgi"].attrib["Name"].lower(),
                         "ca11c036-0102-4a2d-a6ad-f03cfed5d3c9")
        gpu = providers["Victory_HardFault_DxgKrnl"]
        self.assertEqual(gpu.attrib["Name"], "Microsoft-Windows-DxgKrnl")
        self.assertEqual(values(gpu, "Keywords/Keyword"), {"0x0C018001"})

        for profile_name, expect_gpu in (("Cpu", False), ("CpuGpu", True)):
            profile = self.defs.find(f"Profile[@Name='{profile_name}']")
            self.assertIsNotNone(profile)
            self.assertEqual(profile.attrib["LoggingMode"], "File")
            self.assertEqual(values(profile, "Collectors/SystemCollectorId"),
                             {"Victory_HardFault_Kernel"})
            used = values(profile, "Collectors/EventCollectorId/EventProviders/EventProviderId")
            self.assertIn("Victory_HardFault_Dxgi", used)
            self.assertEqual("Victory_HardFault_DxgKrnl" in used, expect_gpu)
            self.assertTrue(used <= providers.keys())

    def test_recording_buffers_are_bounded(self):
        collectors = self.defs.findall("SystemCollector") + self.defs.findall("EventCollector")
        self.assertEqual(len(collectors), 2)
        total_kib = sum(
            int(node.find("BufferSize").attrib["Value"]) * int(node.find("Buffers").attrib["Value"])
            for node in collectors
        )
        self.assertEqual(total_kib, 288 * 1024)


if __name__ == "__main__":
    unittest.main()
