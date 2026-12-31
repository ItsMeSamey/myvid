"""Pure synthetic acceptance cases; no player, compositor, audio or GPU launch."""
import unittest
from performance import buffer_issues, upload_route_issues
from native_raster_oracle import valid_receipt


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
        self.assertEqual([], upload_route_issues(receipt(cuda=475), "cuda", 475))
        self.assertTrue(upload_route_issues(receipt(5, 475), "cuda", 475))
        self.assertTrue(upload_route_issues(receipt(cuda=480, gpu_decoded=475), "cuda", 475))
        self.assertTrue(upload_route_issues(receipt(cuda=480, backend="cuda-fallback"), "cuda", 475))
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


class NativeBuffers(unittest.TestCase):
    def setUp(self):
        self.metrics = receipt(cuda=475)
        self.metrics["video-present-queue-limit"] = 2
        self.graphics = self.metrics["graphics"]
        self.graphics.update(uploaded=480, cpu_uploads=0, cpu_visible_bytes=0, cpu_plane_uploads=0, cuda_copies=480, vaapi_imports=0,
                             cuda_visible_bytes=480 * 24883200, plane_sets_created=1,
                             peak_plane_nominal_bytes=24883200, peak_draw_effect_nominal_bytes=72000,
                             total_effect_bytes=2624)

    def check(self, queue=None):
        return buffer_issues(self.metrics, "cuda", queue, 3840, 2160, 10)

    def test_queue_must_be_observed(self):
        self.assertEqual([], self.check())
        self.assertTrue(self.check(1))
        for limit in [None, False, True, "1", 0, 2]:
            self.metrics["video-present-queue-limit"] = limit
            self.assertTrue(self.check(1))
        self.metrics["video-present-queue-limit"] = 1
        self.assertEqual([], self.check(1))

    def test_reject_hidden_fallback_and_missing_bytes(self):
        for overrides in [dict(cuda_visible_bytes=0), dict(plane_sets_created=0), dict(plane_sets_created=2),
                          dict(peak_plane_nominal_bytes=6220800), dict(uploaded=True),
                          dict(peak_draw_effect_nominal_bytes=72001), dict(total_effect_bytes=72001),
                          dict(cpu_uploads=1, cuda_copies=479, cuda_visible_bytes=479 * 24883200)]:
            with self.subTest(changes=overrides):
                self.metrics["graphics"] = {**self.graphics, **overrides}
                self.assertTrue(self.check())

    def test_software_and_imports_have_no_cuda_bytes(self):
        for key, backend in (("cpu", "software"), ("vaapi", "vaapi")):
            self.graphics.update(cuda_copies=0, cuda_copy_swaps=0, cuda_visible_bytes=0,
                                 cpu_uploads=0, cpu_upload_swaps=0, vaapi_imports=0, vaapi_dmabuf_swaps=0)
            if key == "cpu":
                self.graphics.update(cpu_uploads=480, cpu_upload_swaps=475, cpu_visible_bytes=480 * 24883200, cpu_plane_uploads=1440)
            else:
                self.graphics.update(cpu_visible_bytes=0, cpu_plane_uploads=0, vaapi_imports=480, vaapi_dmabuf_swaps=475, peak_plane_nominal_bytes=0)
            self.assertEqual([], buffer_issues(self.metrics, backend, 2, 3840, 2160, 10))

    def test_planar_upload_receipts(self):
        self.graphics.update(cuda_copies=0, cuda_copy_swaps=0, cuda_visible_bytes=0,
                             cpu_uploads=480, cpu_upload_swaps=475, cpu_visible_bytes=480 * 3110400,
                             cpu_plane_uploads=1440, peak_plane_nominal_bytes=3110400)
        def check():
            return buffer_issues(self.metrics, "software", 2, 1920, 1080, 8)
        self.assertEqual([], check())
        for bad in [dict(cpu_visible_bytes=0), dict(cpu_plane_uploads=1439),
                    dict(plane_sets_created=2), dict(peak_plane_nominal_bytes=6220800)]:
            self.metrics["graphics"] = {**self.graphics, **bad}
            self.assertTrue(check())

    def test_readback_receipt(self):
        row = ("backend=cuda elapsed_ms=250 frames=240 gpu_frames=240 cuda_planes=240 "
               "gl_frames=240 width=3840 height=2160 first_pts=Some(0)\n")
        exact = row + "exact_gl_frames=240\n"
        self.assertTrue(valid_receipt(exact, "cuda"))
        shared = row + "shared_dmabuf_frames=240\n"
        self.assertTrue(valid_receipt(shared, "cuda-shared"))
        self.assertFalse(valid_receipt(exact, "cuda-shared"))
        self.assertFalse(valid_receipt(shared, "cuda"))
        self.assertFalse(valid_receipt(shared + "exact_gl_frames=240\n", "cuda-shared"))
        self.assertFalse(valid_receipt(shared.replace("dmabuf_frames=240", "dmabuf_frames=239"), "cuda-shared"))
        for invalid in (row, exact * 2, exact.replace("3840", "1920"),
                        exact.replace("exact_gl_frames=240", "exact_gl_frames=239")):
            self.assertFalse(valid_receipt(invalid, "cuda"))
        self.assertFalse(valid_receipt(exact, "software"))


if __name__ == "__main__":
    unittest.main()
