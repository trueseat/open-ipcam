package org.trueopenseat.ipcam

import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.trueopenseat.ipcam.Picture.Dim
import org.trueopenseat.ipcam.Restore.Step

class LogicTest {
    private fun facts(sdk: Int) = Restore.Facts(
        sdk = sdk, enabled = true, wanted = true, cameraGranted = true,
        selfReopen = false, canOverlay = false, deviceOwner = false,
    )

    @Test fun restoreDependsOnApiLevel() {
        for (sdk in 26..29) assertEquals("API $sdk", Step.START, Restore.decide(facts(sdk)))
        for (sdk in 30..36) {
            val f = facts(sdk)
            assertEquals("API $sdk", Step.ASK_FOR_TAP, Restore.decide(f))
            assertEquals(Step.ASK_FOR_TAP, Restore.decide(f.copy(selfReopen = true)))
            assertEquals(Step.ASK_FOR_TAP, Restore.decide(f.copy(canOverlay = true)))
            assertEquals(Step.OPEN_ACTIVITY, Restore.decide(f.copy(selfReopen = true, canOverlay = true)))
            assertEquals(Step.START, Restore.decide(f.copy(deviceOwner = true)))
        }
    }

    @Test fun restoreRespectsTheUser() {
        for (sdk in 26..36) {
            val f = facts(sdk).copy(selfReopen = true, canOverlay = true)
            assertEquals(Step.NOTHING, Restore.decide(f.copy(enabled = false)))
            assertEquals(Step.NOTHING, Restore.decide(f.copy(wanted = false)))
            assertEquals(Step.ASK_FOR_PERMISSION, Restore.decide(f.copy(cameraGranted = false)))
            assertEquals(Step.NOTHING, Restore.decide(f.copy(cameraGranted = false, enabled = false)))
        }
    }

    @Test fun sizesFallBackToSmallerOnes() {
        val all = listOf(
            Dim(3264, 2448), Dim(1920, 1080), Dim(1280, 960), Dim(1280, 720),
            Dim(960, 720), Dim(640, 480), Dim(320, 240), Dim(176, 144),
        )
        val c = Picture.candidates(all, 720)
        assertEquals(listOf(Dim(1280, 720), Dim(640, 480), Dim(320, 240), Dim(176, 144)), c)
        assertEquals(Dim(1920, 1080), Picture.candidates(all, 1080).first())
        assertEquals(listOf(Dim(1920, 1080)), Picture.candidates(all.take(2), 480))
        // Too wide for RTP/JPEG.
        assertEquals(listOf(Dim(1920, 1080)), Picture.candidates(listOf(Dim(2048, 1080), Dim(1920, 1080)), 1080))
        assertTrue(Picture.candidates(emptyList(), 720).isEmpty())
    }

    @Test fun rotationFollowsDisplay() {
        // Phone, back camera: upright needs 90; on its side (display 90) none.
        assertEquals(90, Picture.rotation(90, 0, false, 0))
        assertEquals(0, Picture.rotation(90, 90, false, 0))
        assertEquals(180, Picture.rotation(90, 270, false, 0))
        // Front camera turns the other way.
        assertEquals(270, Picture.rotation(270, 0, true, 0))
        assertEquals(0, Picture.rotation(270, 90, true, 0))
        assertEquals(180, Picture.rotation(270, 270, true, 0))
        assertEquals(90, Picture.rotation(0, 90, false, 180))
    }

    @Test fun textureCornersIgnoreDeviceRotation() {
        val identity = floatArrayOf(1f, 0f, 0f, 0f, 0f, 1f, 0f, 0f, 0f, 0f, 1f, 0f, 0f, 0f, 0f, 1f)
        // Rotated, flipped and cropped to 0..0.5 by 0..1.
        val turned = floatArrayOf(0f, -1f, 0f, 0f, -0.5f, 0f, 0f, 0f, 0f, 0f, 1f, 0f, 0.5f, 1f, 0f, 1f)
        assertArrayEquals(floatArrayOf(0f, 0f, 1f, 0f, 0f, 1f, 1f, 1f), Picture.textureCorners(identity, 0), 1e-6f)
        // Turned by 90 clockwise, the top-left shows the source's bottom-left.
        assertArrayEquals(floatArrayOf(0f, 1f, 0f, 0f, 1f, 1f, 1f, 0f), Picture.textureCorners(identity, 90), 1e-6f)
        assertArrayEquals(floatArrayOf(1f, 0f, 1f, 1f, 0f, 0f, 0f, 1f), Picture.textureCorners(identity, 270), 1e-6f)
        assertArrayEquals(floatArrayOf(0f, 0f, .5f, 0f, 0f, 1f, .5f, 1f), Picture.textureCorners(turned, 0), 1e-6f)
    }

    @Test fun exposureRange() {
        val r = listOf(15 to 15, 7 to 30, 15 to 30, 30 to 30)
        assertEquals(15 to 15, Picture.fpsRange(r, 15, false))
        assertEquals(7 to 30, Picture.fpsRange(r, 25, false))
        assertEquals(7 to 30, Picture.fpsRange(r, 15, true))
        assertNull(Picture.fpsRange(emptyList(), 15, false))
    }

    @Test fun encoderAttemptsCoverAllCodecs() {
        val a = Picture.encoderAttempts(listOf("hw", "sw"))
        assertEquals(listOf("hw" to 6, "hw" to 4, "hw" to 3, "sw" to 6, "sw" to 4, "sw" to 3), a)
        assertTrue(Picture.encoderAttempts(emptyList<String>()).isEmpty())
    }

    @Test fun backoffIsBounded() {
        assertEquals(1000, Picture.backoffMs(0))
        for (n in 0..100) assertTrue(Picture.backoffMs(n) in 1000..30_000)
    }

    private val settings = Settings("Hall \"A\"", 8080, "admin", "p\\w\"1é", "id-1")

    @Test fun configJson() {
        val j = JSONObject(settings.copy(recordOnMotion = true).toConfigJson("/x/rec", "/x/tls"))
        assertEquals("Hall \"A\"", j.getString("name"))
        assertEquals("p\\w\"1é", j.getString("password"))
        assertEquals("/x/rec", j.getString("recordings_dir"))
        assertTrue(j.getBoolean("record_on_motion"))
        // Core rejects unknown keys, so this list must match its Config.
        val known = setOf(
            "name", "port", "username", "password", "device_id", "onvif", "record_on_motion", "recordings_dir",
            "tls_dir", "tls_only",
        )
        assertEquals(known, j.keys().asSequence().toSet())
        val none = JSONObject(settings.copy(recordOnMotion = true).toConfigJson(null, "/x/tls"))
        assertTrue(!none.has("recordings_dir") && !none.getBoolean("record_on_motion"))
    }

    @Test fun settingsAreChecked() {
        assertNull(settings.problem())
        assertEquals(Settings.Problem.PORT, settings.copy(port = 80).problem())
        assertEquals(Settings.Problem.NAME, settings.copy(name = " ").problem())
        assertEquals(Settings.Problem.LOGIN, settings.copy(password = "").problem())
        assertEquals(Settings.Problem.LOGIN, settings.copy(username = "a:b").problem())
    }

    @Test fun passwordsAreFresh() {
        val a = Settings.newPassword()
        assertEquals(12, a.length)
        assertNotEquals(a, Settings.newPassword())
    }
}
