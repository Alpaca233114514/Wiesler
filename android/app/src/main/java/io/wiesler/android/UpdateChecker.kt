package io.wiesler.android

import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.URL

enum class UpdateStatus {
    UPDATE_AVAILABLE,
    UP_TO_DATE,
    AHEAD_OF_LATEST
}

data class ReleaseAsset(
    val name: String,
    val size: Long,
    val downloadUrl: String
)

data class UpdateCheckResult(
    val currentVersion: String,
    val latestVersion: String,
    val latestTag: String,
    val status: UpdateStatus,
    val prerelease: Boolean,
    val releaseName: String?,
    val releaseUrl: String,
    val publishedAt: String?,
    val notes: String?,
    val assets: List<ReleaseAsset>,
    val checkedAt: Long,
    val viaProxy: Boolean
)

sealed interface PreReleaseId : Comparable<PreReleaseId> {
    data class Numeric(val value: Long) : PreReleaseId
    data class AlphaNumeric(val value: String) : PreReleaseId

    override fun compareTo(other: PreReleaseId): Int = when (this) {
        is Numeric -> when (other) {
            is Numeric -> value.compareTo(other.value)
            is AlphaNumeric -> -1
        }
        is AlphaNumeric -> when (other) {
            is Numeric -> 1
            is AlphaNumeric -> value.compareTo(other.value)
        }
    }
}

data class SemVer(
    val major: Long,
    val minor: Long,
    val patch: Long,
    val prerelease: List<PreReleaseId> = emptyList()
) : Comparable<SemVer> {

    override fun compareTo(other: SemVer): Int {
        major.compareTo(other.major).takeIf { it != 0 }?.let { return it }
        minor.compareTo(other.minor).takeIf { it != 0 }?.let { return it }
        patch.compareTo(other.patch).takeIf { it != 0 }?.let { return it }
        // SemVer 2.0.0：同主次修订号下，正式版高于预发布版。 / Stable outranks pre-release.
        if (prerelease.isEmpty() && other.prerelease.isEmpty()) return 0
        if (prerelease.isEmpty()) return 1
        if (other.prerelease.isEmpty()) return -1
        val minLen = minOf(prerelease.size, other.prerelease.size)
        for (i in 0 until minLen) {
            val cmp = prerelease[i].compareTo(other.prerelease[i])
            if (cmp != 0) return cmp
        }
        return prerelease.size.compareTo(other.prerelease.size)
    }

    fun canonical(): String {
        val base = "$major.$minor.$patch"
        if (prerelease.isEmpty()) return base
        val pre = prerelease.joinToString(".") {
            when (it) {
                is PreReleaseId.Numeric -> it.value.toString()
                is PreReleaseId.AlphaNumeric -> it.value
            }
        }
        return "$base-$pre"
    }

    companion object {
        fun parse(raw: String): Result<SemVer> = runCatching {
            val trimmed = raw.trim()
            val stripped = if (trimmed.startsWith("v", ignoreCase = true)) trimmed.substring(1) else trimmed
            val withoutBuild = stripped.substringBefore('+')
            val dashIndex = withoutBuild.indexOf('-')
            val core = if (dashIndex >= 0) withoutBuild.substring(0, dashIndex) else withoutBuild
            val prePart = if (dashIndex >= 0) withoutBuild.substring(dashIndex + 1) else null

            val parts = core.split('.')
            require(parts.size == 3) { "版本号格式无效：$raw" }
            fun parseNum(s: String): Long {
                require(s.isNotEmpty() && s.all { it in '0'..'9' }) { "版本号数字段无效：$s" }
                return s.toLong()
            }
            val major = parseNum(parts[0])
            val minor = parseNum(parts[1])
            val patch = parseNum(parts[2])

            val preList = ArrayList<PreReleaseId>()
            if (prePart != null) {
                require(prePart.isNotEmpty()) { "版本号预发布段为空：$raw" }
                for (seg in prePart.split('.')) {
                    require(seg.isNotEmpty() && seg.all { it.isLetterOrDigit() && it.code < 128 || it == '-' }) {
                        "版本号预发布标识无效：$raw"
                    }
                    if (seg.all { it in '0'..'9' }) {
                        preList.add(PreReleaseId.Numeric(seg.toLong()))
                    } else {
                        preList.add(PreReleaseId.AlphaNumeric(seg))
                    }
                }
            }
            SemVer(major, minor, patch, preList)
        }
    }
}

object UpdateChecker {
    const val RELEASES_PAGE_URL = "https://github.com/Alpaca233114514/Wiesler/releases"
    private const val RELEASES_LATEST_API = "https://api.github.com/repos/Alpaca233114514/Wiesler/releases/latest"
    private const val RELEASES_LIST_API = "https://api.github.com/repos/Alpaca233114514/Wiesler/releases?per_page=10"
    private const val REPO_URL_PREFIX = "https://github.com/Alpaca233114514/Wiesler/"
    private const val GITHUB_API_VERSION = "2022-11-28"
    private const val MAX_BODY_BYTES = 262_144
    private const val MAX_NOTES_CHARS = 1200

    // 仅放行本仓库官方 HTTPS Release/下载链接，防止异常响应诱导跳转。
    // Allow only HTTPS links under this repository to guard against untrusted redirects.
    fun validateReleaseUrl(url: String?): String? {
        val trimmed = url?.trim() ?: return null
        if (trimmed.isEmpty() || trimmed.length > 512) return null
        if (trimmed.any { it.isISOControl() || it.isWhitespace() || it == '"' || it == '\'' || it == '<' || it == '>' }) {
            return null
        }
        return if (trimmed == RELEASES_PAGE_URL || trimmed.startsWith(REPO_URL_PREFIX)) trimmed else null
    }

    private fun cleanText(raw: String?, maxChars: Int): String? {
        val text = raw?.trim()?.takeIf { it.isNotEmpty() && it != "null" } ?: return null
        return if (text.length <= maxChars) text else text.take(maxChars) + "…"
    }

    private fun buildResult(
        obj: JSONObject,
        currentRaw: String,
        checkedAt: Long,
        viaProxy: Boolean
    ): Result<UpdateCheckResult> = runCatching {
        if (obj.optBoolean("draft", false)) {
            error("远端发布为草稿状态，已忽略")
        }
        val tagName = obj.optString("tag_name", "").trim()
        require(tagName.isNotEmpty()) { "发布元数据缺少版本号" }
        val current = SemVer.parse(currentRaw).getOrThrow()
        val latest = SemVer.parse(tagName).getOrThrow()
        val status = when {
            latest > current -> UpdateStatus.UPDATE_AVAILABLE
            latest == current -> UpdateStatus.UP_TO_DATE
            else -> UpdateStatus.AHEAD_OF_LATEST
        }
        val releaseUrl = validateReleaseUrl(obj.optString("html_url")) ?: RELEASES_PAGE_URL
        val assetsArray = obj.optJSONArray("assets")
        val assets = ArrayList<ReleaseAsset>()
        if (assetsArray != null) {
            for (i in 0 until assetsArray.length()) {
                val item = assetsArray.optJSONObject(i) ?: continue
                val name = item.optString("name", "").trim()
                val downloadUrl = validateReleaseUrl(item.optString("browser_download_url"))
                if (name.isNotEmpty() && downloadUrl != null) {
                    assets.add(
                        ReleaseAsset(
                            name = name,
                            size = item.optLong("size", 0L).coerceAtLeast(0L),
                            downloadUrl = downloadUrl
                        )
                    )
                }
            }
        }
        UpdateCheckResult(
            currentVersion = current.canonical(),
            latestVersion = latest.canonical(),
            latestTag = tagName,
            status = status,
            prerelease = obj.optBoolean("prerelease", false),
            releaseName = cleanText(obj.optString("name"), 160),
            releaseUrl = releaseUrl,
            publishedAt = cleanText(obj.optString("published_at"), 64),
            notes = cleanText(obj.optString("body"), MAX_NOTES_CHARS),
            assets = assets,
            checkedAt = checkedAt,
            viaProxy = viaProxy
        )
    }

    fun parseLatestReleaseJson(
        body: String,
        currentRaw: String,
        checkedAt: Long,
        viaProxy: Boolean
    ): Result<UpdateCheckResult> = runCatching {
        JSONObject(body)
    }.fold(
        onSuccess = { buildResult(it, currentRaw, checkedAt, viaProxy) },
        onFailure = { Result.failure(IllegalStateException("GitHub 发布元数据解析失败", it)) }
    )

    fun parseReleaseListJson(
        body: String,
        currentRaw: String,
        includePrerelease: Boolean,
        checkedAt: Long,
        viaProxy: Boolean
    ): Result<UpdateCheckResult> {
        val list = runCatching { JSONArray(body) }.getOrElse {
            return Result.failure(IllegalStateException("GitHub 发布列表解析失败", it))
        }
        var bestObj: JSONObject? = null
        var bestVer: SemVer? = null
        for (i in 0 until list.length()) {
            val item = list.optJSONObject(i) ?: continue
            if (item.optBoolean("draft", false)) continue
            if (!includePrerelease && item.optBoolean("prerelease", false)) continue
            val ver = SemVer.parse(item.optString("tag_name", "")).getOrNull() ?: continue
            if (bestVer == null || ver > bestVer) {
                bestVer = ver
                bestObj = item
            }
        }
        val selected = bestObj ?: return Result.failure(IllegalStateException("尚未发现已发布的版本"))
        return buildResult(selected, currentRaw, checkedAt, viaProxy)
    }

    fun check(
        currentVersion: String,
        proxyPort: Int? = null,
        includePrerelease: Boolean = false
    ): Result<UpdateCheckResult> {
        if (proxyPort != null && proxyPort !in 1..65535) {
            return Result.failure(IllegalArgumentException("更新检查代理端口无效"))
        }
        val direct = checkVia(currentVersion, Proxy.NO_PROXY, viaProxy = false, includePrerelease = includePrerelease)
        if (direct.isSuccess || proxyPort == null) return direct
        val proxy = Proxy(Proxy.Type.HTTP, InetSocketAddress("127.0.0.1", proxyPort))
        val viaProxyResult = checkVia(currentVersion, proxy, viaProxy = true, includePrerelease = includePrerelease)
        return viaProxyResult.recoverCatching { proxyErr ->
            val directMsg = direct.exceptionOrNull()?.message ?: "直连失败"
            val proxyMsg = proxyErr.message ?: "代理失败"
            error("直连失败（$directMsg），代理亦失败（$proxyMsg）")
        }
    }

    private fun checkVia(
        currentVersion: String,
        proxy: Proxy,
        viaProxy: Boolean,
        includePrerelease: Boolean
    ): Result<UpdateCheckResult> {
        val now = System.currentTimeMillis()
        if (includePrerelease) {
            val (code, body) = fetchHttps(RELEASES_LIST_API, proxy, currentVersion).getOrElse {
                return Result.failure(it)
            }
            return when (code) {
                200 -> parseReleaseListJson(body, currentVersion, true, now, viaProxy)
                403, 429 -> Result.failure(IllegalStateException("GitHub API 触发频率限制，请稍后再试"))
                404 -> Result.failure(IllegalStateException("仓库尚未发布任何版本"))
                else -> Result.failure(IllegalStateException("GitHub 更新接口返回 HTTP $code"))
            }
        }

        val (code, body) = fetchHttps(RELEASES_LATEST_API, proxy, currentVersion).getOrElse {
            return Result.failure(it)
        }
        return when (code) {
            200 -> parseLatestReleaseJson(body, currentVersion, now, viaProxy)
            404 -> {
                // 仓库尚无正式版时回退查发布列表，保留 prerelease=true 明确标注。
                // Fall back to release list when only pre-releases exist, preserving prerelease=true.
                val (listCode, listBody) = fetchHttps(RELEASES_LIST_API, proxy, currentVersion).getOrElse {
                    return Result.failure(it)
                }
                when (listCode) {
                    200 -> parseReleaseListJson(listBody, currentVersion, true, now, viaProxy)
                    403, 429 -> Result.failure(IllegalStateException("GitHub API 触发频率限制，请稍后再试"))
                    404 -> Result.failure(IllegalStateException("仓库尚未发布任何版本"))
                    else -> Result.failure(IllegalStateException("GitHub 更新接口返回 HTTP $listCode"))
                }
            }
            403, 429 -> Result.failure(IllegalStateException("GitHub API 触发频率限制，请稍后再试"))
            else -> Result.failure(IllegalStateException("GitHub 更新接口返回 HTTP $code"))
        }
    }

    private fun fetchHttps(url: String, proxy: Proxy, currentVersion: String): Result<Pair<Int, String>> = runCatching {
        val connection = URL(url).openConnection(proxy) as HttpURLConnection
        try {
            connection.connectTimeout = 6000
            connection.readTimeout = 12000
            connection.instanceFollowRedirects = false
            connection.useCaches = false
            connection.setRequestProperty("Accept", "application/vnd.github+json")
            connection.setRequestProperty("X-GitHub-Api-Version", GITHUB_API_VERSION)
            connection.setRequestProperty("User-Agent", "Wiesler-Android/$currentVersion")
            val code = connection.responseCode
            val body = if (code == 200) readBounded(connection, MAX_BODY_BYTES) else ""
            code to body
        } catch (err: java.net.SocketTimeoutException) {
            throw IllegalStateException("检查更新超时，请确认可访问 GitHub 或连接本地代理", err)
        } catch (err: javax.net.ssl.SSLException) {
            throw IllegalStateException("检查更新 TLS 证书校验失败", err)
        } finally {
            connection.disconnect()
        }
    }

    private fun readBounded(connection: HttpURLConnection, limit: Int): String {
        val output = ByteArrayOutputStream()
        connection.inputStream.use { input ->
            val buffer = ByteArray(4096)
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                if (output.size() + read > limit) error("更新服务响应体超出安全上限")
                output.write(buffer, 0, read)
            }
        }
        return output.toString(Charsets.UTF_8.name())
    }
}
