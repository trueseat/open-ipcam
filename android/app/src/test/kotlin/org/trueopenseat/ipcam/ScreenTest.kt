package org.trueopenseat.ipcam

import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.os.Looper
import android.view.View
import android.widget.Button
import android.widget.ScrollView
import android.widget.Spinner
import android.widget.Switch
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowCameraCharacteristics
import java.util.concurrent.TimeUnit

/** The real screen on simulated Android; the service itself does not run. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class ScreenTest {
    private val app = RuntimeEnvironment.getApplication()
    private val prefs = Prefs(app)

    @Before
    fun setUp() {
        shadowOf(app).grantPermissions(android.Manifest.permission.CAMERA)
        prefs.load()
        prefs.setupDone = true
        prefs.enabled = true
    }

    private fun addCamera(id: String, facing: Int) {
        val c = ShadowCameraCharacteristics.newCameraCharacteristics()
        shadowOf(c).set(CameraCharacteristics.LENS_FACING, facing)
        shadowOf(app.getSystemService(CameraManager::class.java)).addCamera(id, c)
    }

    private fun addBoth() {
        addCamera("0", CameraMetadata.LENS_FACING_BACK)
        addCamera("1", CameraMetadata.LENS_FACING_FRONT)
    }

    private fun open() = Robolectric.buildActivity(MainActivity::class.java).setup().get().also { settle() }

    // Not idle(): the screen refreshes itself for ever.
    private fun settle() = shadowOf(Looper.getMainLooper()).idleFor(900, TimeUnit.MILLISECONDS)

    private fun MainActivity.shown(id: Int) = findViewById<View>(id).isShown
    private fun MainActivity.click(id: Int) {
        assertTrue(findViewById<View>(id).performClick())
        settle()
    }

    @Test
    fun changeSettingsScrollsToTheForm() {
        addBoth()
        val a = open()
        val scroll = a.findViewById<ScrollView>(R.id.scroll)
        assertFalse(a.shown(R.id.setup_card))
        assertEquals(0, scroll.scrollY)

        a.click(R.id.edit)
        assertTrue(a.shown(R.id.setup_card))
        val top = a.findViewById<View>(R.id.setup_card).top
        assertTrue(top > 0)
        assertEquals(top, scroll.scrollY)

        a.click(R.id.edit)
        assertFalse(a.shown(R.id.setup_card))
    }

    @Test
    fun switchesBetweenFrontAndBack() {
        addBoth()
        val a = open()
        val button = a.findViewById<Button>(R.id.switch_camera)
        assertEquals(a.getString(R.string.use_front), button.text)
        a.click(R.id.switch_camera)
        assertTrue(prefs.frontCamera)
        assertEquals(a.getString(R.string.use_back), button.text)
        a.click(R.id.switch_camera)
        assertFalse(prefs.frontCamera)
    }

    @Test
    fun formSavesTheCamera() {
        addBoth()
        val a = open()
        a.click(R.id.edit)
        assertTrue(a.shown(R.id.lens))
        a.findViewById<Spinner>(R.id.lens).setSelection(1)
        a.click(R.id.start)
        assertTrue(prefs.frontCamera)
    }

    @Test
    fun formShowsWhatHomeAssistantChose() {
        addBoth()
        val a = open()
        prefs.saveControl("ffc", "on")
        a.click(R.id.edit)
        assertEquals(1, a.findViewById<Spinner>(R.id.lens).selectedItemPosition)
    }

    @Test
    fun encryptedOnlyLeavesOneWayIn() {
        val a = open()
        val others = listOf(R.id.ha_ipwebcam, R.id.copy_ipwebcam, R.id.ha_onvif, R.id.copy_onvif)
        assertTrue((others + R.id.ha_own).all { a.shown(it) })
        a.click(R.id.edit)
        // A switch reports no click, as it has no click listener.
        for (id in listOf(R.id.more, R.id.tls_only)) a.findViewById<Switch>(id).isChecked = true
        settle()
        assertTrue(a.shown(R.id.tls_only))
        assertFalse(a.findViewById<View>(R.id.onvif).isEnabled)
        a.click(R.id.start)
        assertTrue(prefs.load().tlsOnly)
        assertTrue(a.shown(R.id.ha_own))
        assertTrue(others.none { a.shown(it) })
    }

    @Test
    fun oneCameraNeedsNoChoice() {
        addCamera("0", CameraMetadata.LENS_FACING_FRONT)
        val a = open()
        a.click(R.id.edit)
        assertFalse(a.shown(R.id.switch_camera))
        assertFalse(a.shown(R.id.lens))
    }

    @Test
    fun aStoppedCameraCanBeStartedAfterReopening() {
        prefs.enabled = false
        assertTrue(open().shown(R.id.start))
    }
}
