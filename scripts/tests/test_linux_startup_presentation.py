import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from profile_startup_linux import MainPresentation


class MainPresentationTests(unittest.TestCase):
    def setUp(self):
        self.trace = MainPresentation()
        for packet in (
            "xdg_wm_base#1.get_xdg_surface(new id xdg_surface#2, wl_surface#3)",
            "xdg_surface#2.get_toplevel(new id xdg_toplevel#4)",
            'xdg_toplevel#4.set_title("BMCBL")',
            "wp_presentation#5.clock_id(1)",
        ):
            self.assertIsNone(self.trace.consume(packet))

    def request(self, surface=3):
        self.trace.consume(f"wp_presentation#5.feedback(wl_surface#{surface}, new id wp_presentation_feedback#6)")

    def present(self):
        return self.trace.consume("wp_presentation_feedback#6.presented(1, 8, 25, 16666667, 0, 1, 4)")

    def test_main_window_native_seconds_are_64_bit(self):
        self.request()
        self.assertEqual(self.present(), ((1 << 32) + 8) * 10**9 + 25)

    def test_subsurface_and_unknown_feedback_do_not_count(self):
        self.assertIsNone(self.present())
        self.request(surface=20)
        self.assertIsNone(self.present())

    def test_commit_attach_callback_and_discard_are_not_presentation(self):
        self.request()
        for packet in ("wl_surface#3.attach(wl_buffer#8, 0, 0)", "wl_surface#3.commit()",
                       "wl_callback#11.done(1234)", "wp_presentation_feedback#6.discarded()"):
            self.assertIsNone(self.trace.consume(packet))
        self.assertIsNone(self.present())

    def test_only_post_ack_empty_commits_before_first_buffer_are_counted(self):
        for line in ("wl_surface#3.commit()", "xdg_surface#2.ack_configure(42)",
                     "wl_surface#7.commit()", "wl_surface#3.commit()", "wl_surface#3.commit()",
                     "wl_surface#3.attach(wl_buffer#13, 0, 0)", "wl_surface#3.commit()"):
            self.trace.consume(line)
        self.assertEqual(self.trace.empty_before_buffer, {"3": 2})

    def test_different_clock_is_rejected(self):
        self.trace.consume("wp_presentation#5.clock_id(0)")
        self.request()
        self.assertIsNone(self.present())


if __name__ == "__main__":
    unittest.main()
