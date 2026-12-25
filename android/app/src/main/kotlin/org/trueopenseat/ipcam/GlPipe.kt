package org.trueopenseat.ipcam

import android.graphics.SurfaceTexture
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLExt
import android.opengl.EGLSurface
import android.opengl.GLES11Ext
import android.opengl.GLES20
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Takes camera frames as a texture and draws them, turned upright and scaled, to any
 * number of surfaces: the H.264 encoder and the preview. Encoders can thus come and go
 * without interrupting the camera. Everything runs on its own thread.
 */
class GlPipe {
    private class Output(val surface: EGLSurface, val dim: Picture.Dim, val intervalNs: Long) {
        var lastNs = Long.MIN_VALUE
    }

    private val handler = SafeHandler.onNewThread("ipcam-gl")
    private var display = EGL14.EGL_NO_DISPLAY
    private var context = EGL14.EGL_NO_CONTEXT
    private var config: EGLConfig? = null
    private var idle: EGLSurface = EGL14.EGL_NO_SURFACE
    private var program = 0
    private var texture = 0
    private var input: SurfaceTexture? = null
    private var inputSurface: Surface? = null
    private val outputs = HashMap<String, Output>()
    private val matrix = FloatArray(16)
    private val corners = floats(floatArrayOf(-1f, 1f, 1f, 1f, -1f, -1f, 1f, -1f))
    private val texCoords = floats(FloatArray(8))

    /** Clockwise turn applied to the sensor's picture. */
    @Volatile
    var rotation = 0

    /** A fresh surface for the camera; the previous one becomes invalid. */
    fun newInput(dim: Picture.Dim): Surface {
        var result: Surface? = null
        handler.runAndWait(5000) {
            if (display == EGL14.EGL_NO_DISPLAY) setUp()
            makeCurrent(idle)
            releaseInput()
            val st = SurfaceTexture(texture)
            st.setDefaultBufferSize(dim.width, dim.height)
            st.setOnFrameAvailableListener({ if (it === input) draw(it) }, handler)
            input = st
            result = Surface(st).also { inputSurface = it }
        }
        return checkNotNull(result) { "graphics not available" }
    }

    fun addOutput(key: String, target: Surface, dim: Picture.Dim, fps: Int): Boolean {
        var ok = false
        handler.runAndWait {
            if (display == EGL14.EGL_NO_DISPLAY) setUp()
            drop(key)
            val s = EGL14.eglCreateWindowSurface(display, config, target, intArrayOf(EGL14.EGL_NONE), 0)
            if (s != null && s != EGL14.EGL_NO_SURFACE) {
                // A little early is fine: frame times jitter.
                outputs[key] = Output(s, dim, 1_000_000_000L / fps * 8 / 10)
                ok = true
            } else {
                Log.w(TAG, "no EGL surface for $key: ${EGL14.eglGetError()}")
            }
        }
        return ok
    }

    /** After this returns the target surface is no longer used. */
    fun removeOutput(key: String) {
        handler.runAndWait { drop(key) }
    }

    fun release() {
        handler.post {
            outputs.keys.toList().forEach(::drop)
            if (display != EGL14.EGL_NO_DISPLAY) {
                releaseInput()
                EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
                EGL14.eglDestroySurface(display, idle)
                EGL14.eglDestroyContext(display, context)
                EGL14.eglReleaseThread()
                // The display is shared with the rest of the process and stays.
                display = EGL14.EGL_NO_DISPLAY
            }
        }
        handler.looper.quitSafely()
    }

    private fun releaseInput() {
        inputSurface?.release()
        input?.release()
        inputSurface = null
        input = null
    }

    private fun drop(key: String) {
        val o = outputs.remove(key) ?: return
        makeCurrent(idle)
        EGL14.eglDestroySurface(display, o.surface)
    }

    private fun draw(st: SurfaceTexture) {
        makeCurrent(idle)
        st.updateTexImage()
        val ns = st.timestamp
        if (outputs.isEmpty()) return
        st.getTransformMatrix(matrix)
        texCoords.clear()
        texCoords.put(Picture.textureCorners(matrix, rotation)).position(0)
        for ((key, o) in outputs.toMap()) {
            // Also passes when the clock jumped back.
            if (o.lastNs != Long.MIN_VALUE && ns - o.lastNs in 0 until o.intervalNs) continue
            o.lastNs = ns
            if (!EGL14.eglMakeCurrent(display, o.surface, o.surface, context)) {
                Log.w(TAG, "output $key lost")
                drop(key)
                continue
            }
            GLES20.glViewport(0, 0, o.dim.width, o.dim.height)
            GLES20.glUseProgram(program)
            GLES20.glActiveTexture(GLES20.GL_TEXTURE0)
            GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texture)
            GLES20.glEnableVertexAttribArray(0)
            GLES20.glEnableVertexAttribArray(1)
            GLES20.glVertexAttribPointer(0, 2, GLES20.GL_FLOAT, false, 0, corners)
            GLES20.glVertexAttribPointer(1, 2, GLES20.GL_FLOAT, false, 0, texCoords)
            GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)
            EGLExt.eglPresentationTimeANDROID(display, o.surface, ns)
            if (!EGL14.eglSwapBuffers(display, o.surface)) {
                Log.w(TAG, "output $key lost")
                drop(key)
            }
        }
        makeCurrent(idle)
    }

    private fun makeCurrent(s: EGLSurface) {
        check(EGL14.eglMakeCurrent(display, s, s, context)) { "eglMakeCurrent: ${EGL14.eglGetError()}" }
    }

    private fun setUp() {
        val d = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
        val version = IntArray(2)
        check(EGL14.eglInitialize(d, version, 0, version, 1)) { "eglInitialize" }
        val want = intArrayOf(
            EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8,
            EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
            EGL14.EGL_SURFACE_TYPE, EGL14.EGL_WINDOW_BIT or EGL14.EGL_PBUFFER_BIT,
            EGLExt.EGL_RECORDABLE_ANDROID, 1,
            EGL14.EGL_NONE,
        )
        val configs = arrayOfNulls<EGLConfig>(1)
        val count = IntArray(1)
        check(EGL14.eglChooseConfig(d, want, 0, configs, 0, 1, count, 0) && count[0] > 0) { "eglChooseConfig" }
        config = configs[0]
        val attrs = intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE)
        context = EGL14.eglCreateContext(d, config, EGL14.EGL_NO_CONTEXT, attrs, 0)
        check(context != EGL14.EGL_NO_CONTEXT) { "eglCreateContext" }
        val one = intArrayOf(EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE)
        idle = EGL14.eglCreatePbufferSurface(d, config, one, 0)
        display = d
        makeCurrent(idle)
        program = GLES20.glCreateProgram()
        for ((type, source) in listOf(GLES20.GL_VERTEX_SHADER to VERTEX, GLES20.GL_FRAGMENT_SHADER to FRAGMENT)) {
            val shader = GLES20.glCreateShader(type)
            GLES20.glShaderSource(shader, source)
            GLES20.glCompileShader(shader)
            GLES20.glAttachShader(program, shader)
        }
        GLES20.glBindAttribLocation(program, 0, "pos")
        GLES20.glBindAttribLocation(program, 1, "tex")
        GLES20.glLinkProgram(program)
        val linked = IntArray(1)
        GLES20.glGetProgramiv(program, GLES20.GL_LINK_STATUS, linked, 0)
        check(linked[0] != 0) { "shader: ${GLES20.glGetProgramInfoLog(program)}" }
        val names = IntArray(1)
        GLES20.glGenTextures(1, names, 0)
        texture = names[0]
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, texture)
        for (p in listOf(GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_TEXTURE_MAG_FILTER)) {
            GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, p, GLES20.GL_LINEAR)
        }
        for (p in listOf(GLES20.GL_TEXTURE_WRAP_S, GLES20.GL_TEXTURE_WRAP_T)) {
            GLES20.glTexParameteri(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, p, GLES20.GL_CLAMP_TO_EDGE)
        }
    }

    private companion object {
        const val VERTEX = """
            attribute vec2 pos;
            attribute vec2 tex;
            varying vec2 uv;
            void main() { gl_Position = vec4(pos, 0.0, 1.0); uv = tex; }"""
        const val FRAGMENT = """#extension GL_OES_EGL_image_external : require
            precision mediump float;
            varying highp vec2 uv;
            uniform samplerExternalOES camera;
            void main() { gl_FragColor = texture2D(camera, uv); }"""

        fun floats(a: FloatArray) = ByteBuffer.allocateDirect(a.size * 4).order(ByteOrder.nativeOrder())
            .asFloatBuffer().apply { put(a).position(0) }
    }
}
