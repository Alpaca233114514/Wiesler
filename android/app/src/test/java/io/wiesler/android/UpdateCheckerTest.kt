package io.wiesler.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UpdateCheckerTest {
    @Test
    fun semverFollowsSemver2Precedence() {
        val v = { s: String -> SemVer.parse(s).getOrThrow() }
        assertTrue(v("v0.2.0") > v("0.1.1"))
        assertTrue(v("0.1.10") > v("0.1.2"))
        assertTrue(v("0.2.0") > v("0.2.0-rc.1"))
        assertTrue(v("0.2.0-rc.10") > v("0.2.0-rc.2"))
        assertTrue(v("0.2.0-beta.1") > v("0.2.0-alpha.9"))
        assertEquals(v("v0.1.1+build.9"), v("0.1.1"))
        assertTrue(SemVer.parse("bad").isFailure)
        assertTrue(SemVer.parse("1.2").isFailure)
        assertTrue(SemVer.parse("1.2.3-").isFailure)
    }

    @Test
    fun parsesLatestReleaseAndFiltersUntrustedUrls() {
        val json = """
            {
              "tag_name": "v0.2.0",
              "name": "Wiesler v0.2.0",
              "html_url": "https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.2.0",
              "published_at": "2026-11-28T10:00:00Z",
              "body": "Update checker support",
              "draft": false,
              "prerelease": false,
              "assets": [
                {
                  "name": "Wiesler-v0.2.0-android.apk",
                  "size": 2048000,
                  "browser_download_url": "https://github.com/Alpaca233114514/Wiesler/releases/download/v0.2.0/Wiesler-v0.2.0-android.apk"
                },
                {
                  "name": "untrusted.apk",
                  "size": 100,
                  "browser_download_url": "https://evil.example/a.apk"
                }
              ]
            }
        """.trimIndent()
        val res = UpdateChecker.parseLatestReleaseJson(json, "0.1.1", 1000L, false).getOrThrow()
        assertEquals(UpdateStatus.UPDATE_AVAILABLE, res.status)
        assertEquals("0.2.0", res.latestVersion)
        assertEquals("v0.2.0", res.latestTag)
        assertFalse(res.prerelease)
        assertEquals(1, res.assets.size)
        assertEquals("Wiesler-v0.2.0-android.apk", res.assets[0].name)

        val same = UpdateChecker.parseLatestReleaseJson(json, "0.2.0", 1000L, false).getOrThrow()
        assertEquals(UpdateStatus.UP_TO_DATE, same.status)

        val ahead = UpdateChecker.parseLatestReleaseJson(json, "0.3.0", 1000L, false).getOrThrow()
        assertEquals(UpdateStatus.AHEAD_OF_LATEST, ahead.status)
    }

    @Test
    fun releaseListSkipsDraftsAndRespectsPrereleaseFlag() {
        val json = """
            [
              {"tag_name": "v0.3.0", "html_url": "https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.3.0", "draft": true, "prerelease": false},
              {"tag_name": "v0.2.0-rc.1", "html_url": "https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.2.0-rc.1", "draft": false, "prerelease": true},
              {"tag_name": "v0.1.1", "html_url": "https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.1.1", "draft": false, "prerelease": false}
            ]
        """.trimIndent()
        val stable = UpdateChecker.parseReleaseListJson(json, "0.1.1", false, 1000L, false).getOrThrow()
        assertEquals("0.1.1", stable.latestVersion)
        assertEquals(UpdateStatus.UP_TO_DATE, stable.status)

        val pre = UpdateChecker.parseReleaseListJson(json, "0.1.1", true, 1000L, true).getOrThrow()
        assertEquals("0.2.0-rc.1", pre.latestVersion)
        assertEquals(UpdateStatus.UPDATE_AVAILABLE, pre.status)
        assertTrue(pre.prerelease)
        assertTrue(pre.viaProxy)
    }

    @Test
    fun validatesReleaseUrlsAndProxyPorts() {
        assertNotNull(UpdateChecker.validateReleaseUrl(UpdateChecker.RELEASES_PAGE_URL))
        assertNotNull(UpdateChecker.validateReleaseUrl("https://github.com/Alpaca233114514/Wiesler/releases/tag/v0.2.0"))
        assertNull(UpdateChecker.validateReleaseUrl("https://example.com/Wiesler"))
        assertNull(UpdateChecker.validateReleaseUrl("javascript:alert(1)"))
        assertTrue(UpdateChecker.check("0.1.1", proxyPort = 70000).isFailure)
        assertTrue(UpdateChecker.check("0.1.1", proxyPort = 0).isFailure)
    }
}
