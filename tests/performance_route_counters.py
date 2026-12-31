"""Pure synthetic acceptance cases; no player, compositor, audio or GPU launch."""
import unittest
from performance import upload_route_issues


def receipt(cpu=0, cuda=0, vaapi=0, *, paints=480, hardware_paints=None,
            gpu_decoded=480, backend="cuda"):
    if hardware_paints is None:
        hardware_paints = paints - cpu
    return {
        "presented": paints,
        "actual_swaps": cpu + cuda + vaapi,
        "hardware_surface_paints": hardware_paints,
        "gpu_decoded": gpu_decoded,
        "backend": backend,
        "graphics": {"cpu_upload_swaps": cpu, "cuda_copy_swaps": cuda,
                     "vaapi_dmabuf_swaps": vaapi},
    }


class UploadRoutes(unittest.TestCase):
    def test_cuda_route_and_fallback(self):
        self.assertEqual([], upload_route_issues(receipt(5, 475), "cuda", 475))
        self.assertTrue(upload_route_issues(receipt(6, 474), "cuda", 475))
        self.assertTrue(upload_route_issues(receipt(480), "cuda", 475))

    def test_no_swap_is_not_display(self):
        self.assertTrue(upload_route_issues(receipt(), "cuda", 475))
        self.assertTrue(upload_route_issues(receipt(vaapi=480), "cuda", 475))
        self.assertEqual([], upload_route_issues(
            receipt(vaapi=480, backend="vaapi"), "auto", 475))

    def test_vaapi_requires_imports_at_every_accepted_swap(self):
        self.assertEqual([], upload_route_issues(
            receipt(vaapi=480, backend="vaapi"), "vaapi", 475))
        for invalid in (
            receipt(480, backend="vaapi"),
            receipt(1, vaapi=479, backend="vaapi"),
            receipt(vaapi=480, gpu_decoded=479, backend="vaapi"),
            receipt(vaapi=480, backend="software"),
            receipt(cuda=480, backend="vaapi"),
            receipt(vaapi=474, backend="vaapi"),
        ):
            with self.subTest(invalid=invalid):
                self.assertTrue(upload_route_issues(invalid, "vaapi", 475))

    def test_software_route(self):
        self.assertEqual([], upload_route_issues(
            receipt(480, hardware_paints=0, gpu_decoded=0, backend="software"), "software", 475))
        self.assertTrue(upload_route_issues(
            receipt(479, 1, hardware_paints=1, gpu_decoded=1, backend="software"), "software", 475))

    def test_exact_partition_and_old_schema(self):
        broken = receipt(cuda=480)
        broken["actual_swaps"] -= 1
        self.assertTrue(upload_route_issues(broken, "cuda", 475))
        broken = receipt(cuda=480, hardware_paints=479)
        self.assertTrue(upload_route_issues(broken, "cuda", 475))
        broken = receipt(1, 479, hardware_paints=480)
        self.assertTrue(upload_route_issues(broken, "cuda", 475))
        broken = receipt(cuda=480)
        broken["graphics"]["cpu_upload_swaps"] = False
        self.assertTrue(upload_route_issues(broken, "cuda", 475))
        self.assertTrue(upload_route_issues({"zero_copy_presented": 480}, "cuda", 475))


if __name__ == "__main__":
    unittest.main()
