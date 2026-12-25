package org.trueopenseat.ipcam

import kotlin.math.abs

/** Size, rotation and rate arithmetic; free of Android classes. */
object Picture {
    /** RTP cannot carry larger JPEGs. */
    const val MAX_SIDE = 2040

    data class Dim(val width: Int, val height: Int) {
        val pixels get() = width * height
        fun turned(rotation: Int) = if (rotation % 180 == 0) this else Dim(height, width)
    }

    /**
     * Sizes to try, best first: the wanted height or the next below, 16:9 before other
     * shapes, then ever smaller ones for devices that cannot run all streams at once.
     */
    fun candidates(available: List<Dim>, wantedHeight: Int): List<Dim> {
        val even = available.distinct()
            .filter { it.width % 2 == 0 && it.height % 2 == 0 && it.width in it.height..MAX_SIDE }
        val small = even.filter { it.height in 144..wantedHeight && it.width <= wantedHeight * 2 }
        val usable = small.ifEmpty { listOfNotNull(even.minByOrNull { it.pixels }) }
        return usable.groupBy { it.height }.toSortedMap(reverseOrder()).values.map { same ->
            same.minWith(compareBy<Dim>({ abs(it.width * 9 - it.height * 16) }, { -it.width }))
        }
    }

    /** Clockwise turn that makes the picture upright as the display is used now. */
    fun rotation(sensorOrientation: Int, displayDegrees: Int, front: Boolean, extra: Int): Int {
        val r = if (front) sensorOrientation + displayDegrees else sensorOrientation - displayDegrees
        return Math.floorMod(r + extra, 360) / 90 * 90
    }

    /**
     * Texture coordinates for the corners top-left, top-right, bottom-left, bottom-right
     * of the output. Only the crop is taken from the SurfaceTexture [matrix]: its
     * rotation and mirroring vary between devices, while the buffer itself always has
     * the sensor's orientation, like the YUV frames.
     */
    fun textureCorners(matrix: FloatArray, rotation: Int): FloatArray {
        val us = listOf(matrix[12], matrix[0] + matrix[12], matrix[4] + matrix[12], matrix[0] + matrix[4] + matrix[12])
        val vs = listOf(matrix[13], matrix[1] + matrix[13], matrix[5] + matrix[13], matrix[1] + matrix[5] + matrix[13])
        val (u0, v0) = us.min() to vs.min()
        val (du, dv) = us.max() - u0 to vs.max() - v0
        val out = FloatArray(8)
        for (i in 0..3) {
            val x = (i % 2).toFloat()
            val y = (i / 2).toFloat()
            val (u, v) = when (rotation) {
                90 -> y to 1 - x
                180 -> 1 - x to 1 - y
                270 -> 1 - y to x
                else -> x to y
            }
            out[2 * i] = u0 + u * du
            out[2 * i + 1] = v0 + v * dv
        }
        return out
    }

    /** Bits per second for H.264 of ordinary indoor scenes. */
    fun bitrate(d: Dim, fps: Int): Int = (d.pixels.toLong() * fps / 9).coerceIn(250_000, 8_000_000).toInt()

    /**
     * The camera's exposure rate range as (min, max). In the dark a low minimum allows
     * long exposures, which [night] prefers.
     */
    fun fpsRange(ranges: List<Pair<Int, Int>>, wanted: Int, night: Boolean): Pair<Int, Int>? {
        val fitting = ranges.filter { it.second >= wanted }.ifEmpty { ranges }
        val nearest = fitting.minOfOrNull { abs(it.second - wanted) } ?: return null
        val top = fitting.filter { abs(it.second - wanted) == nearest }
        return if (night) ranges.minWith(compareBy({ it.first }, { -it.second }))
        else top.minBy { it.first }
    }

    /** What to try for H.264, by number of failures: each codec at falling sizes (in sixths). */
    fun <T> encoderAttempts(codecs: List<T>): List<Pair<T, Int>> =
        codecs.flatMap { c -> listOf(6, 4, 3).map { c to it } }

    /** Waiting time before attempt [n] (from 0) to reopen the camera or a codec. */
    fun backoffMs(n: Int): Long = (1000L shl n.coerceIn(0, 5)).coerceAtMost(30_000)
}
