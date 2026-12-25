package org.trueopenseat.ipcam

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.trueopenseat.ipcam.HangLimit.Action

class PoliciesTest {
    private val minute = 60_000L

    @Test fun oneReclaimKeepsTheSize() {
        val p = EncoderPlan(listOf("full", "half"))
        p.worked()
        assertEquals(1000L, p.failed(0))
        assertEquals("full", p.current)
        p.healthy()
        repeat(EncoderPlan.STRIKES - 1) { p.failed(0) }
        assertEquals("full", p.current)
        p.failed(0)
        assertEquals("half", p.current)
    }

    @Test fun unprovenAttemptsAreLeftAtOnce() {
        val p = EncoderPlan(listOf("a", "b", "c"))
        assertEquals(EncoderPlan.QUICK, p.failed(0))
        assertEquals("b", p.current)
    }

    @Test fun givesUpAfterTwoFullRounds() {
        val p = EncoderPlan(listOf("a", "b"))
        repeat(3) { assertNotNull(p.failed(0)) }
        assertNull(p.failed(0))
        val none = EncoderPlan(emptyList<String>())
        assertNull(none.current)
        assertNull(none.failed(0))
    }

    @Test fun neverGivesUpOnceItWorked() {
        val p = EncoderPlan(listOf("a", "b"))
        p.worked()
        repeat(100) { assertNotNull(p.failed(0)) }
    }

    @Test fun fullSizeIsTriedAgainEverMoreRarely() {
        val p = EncoderPlan(listOf("a", "b", "c", "d"))
        repeat(3) { p.failed(0) }
        assertEquals("d", p.current)
        p.worked()
        assertFalse(p.bestIsDue(9 * minute))
        assertTrue(p.bestIsDue(10 * minute))
        p.tryBest()
        assertEquals("a", p.current)
        // Straight back to what worked, not through b and c.
        assertEquals(EncoderPlan.QUICK, p.failed(10 * minute))
        assertEquals("d", p.current)
        assertFalse(p.bestIsDue(29 * minute))
        assertTrue(p.bestIsDue(30 * minute))
        p.tryBest()
        p.healthy()
        assertFalse(p.bestIsDue(Long.MAX_VALUE))
    }

    @Test fun unlockWindowDoesNotNag() {
        val l = UnlockLimit()
        repeat(UnlockLimit.MAX) { assertTrue(l.allow(it * minute)) }
        assertFalse(l.allow(15 * minute))
        assertTrue(l.allow(UnlockLimit.PAUSE + 15 * minute))
        assertFalse(l.allow(UnlockLimit.PAUSE + 30 * minute))
        l.succeeded()
        assertTrue(l.allow(UnlockLimit.PAUSE + 31 * minute))
        l.refused()
        assertFalse(l.allow(100 * UnlockLimit.PAUSE))
    }

    @Test fun hangsAreCountedAfresh() {
        val h = HangLimit()
        var now = HangLimit.CALM + 1
        repeat(HangLimit.MAX) { assertEquals(Action.REPLACE, h.hung(now++)) }
        assertEquals(Action.GIVE_UP, h.hung(now))
        assertEquals(Action.WAIT, h.hung(now + minute))
        assertEquals(Action.REPLACE, h.hung(now + HangLimit.CALM + 1))
        for (i in 1..100) assertEquals(Action.REPLACE, h.hung(now + (HangLimit.CALM + 1) * (i + 1)))
    }
}
