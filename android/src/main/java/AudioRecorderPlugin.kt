package com.audio_recorder

import android.Manifest
import android.app.Activity
import android.media.MediaMetadataRetriever
import android.media.MediaRecorder
import android.os.Build
import android.os.SystemClock
import android.util.Log
import app.tauri.PermissionState
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit

@InvokeArg
class RecordingConfigArgs {
    var outputPath: String = ""
    var quality: String = "medium"
    var maxDuration: Int = 0
    var progressInterval: Int = 0
}

@TauriPlugin(
    permissions = [
        Permission(strings = [Manifest.permission.RECORD_AUDIO], alias = "microphone")
    ]
)
class AudioRecorderPlugin(private val activity: Activity) : Plugin(activity) {
    /**
     * Every command body runs here.
     *
     * Tauri delivers commands on the Android main thread, and `MediaRecorder`
     * `prepare()`/`start()`/`stop()` each block for long enough to be an ANR
     * risk there. A single thread also means all recorder state is touched by
     * exactly one thread, so the auto-stop timer cannot race a manual stop.
     */
    private val worker = Executors.newSingleThreadScheduledExecutor { runnable ->
        Thread(runnable, "audio-recorder").apply { isDaemon = true }
    }
    private val audioFocus = AudioFocusController(activity)

    private var mediaRecorder: MediaRecorder? = null
    private var currentFilePath: String? = null
    private var recordingStartTime: Long = 0
    private var pausedDuration: Long = 0
    private var pauseStartTime: Long? = null
    private var isRecording: Boolean = false
    private var currentSampleRate: Int = 44100
    private var currentChannels: Int = 1
    private var maxDurationMs: Long = 0
    private var maxDurationTask: ScheduledFuture<*>? = null
    private var progressTask: ScheduledFuture<*>? = null

    /**
     * Outcome of a recording that ended on its own, still owed to the next
     * `stopRecording()`.
     */
    private var uncollected: ((Invoke) -> Unit)? = null

    companion object {
        private const val TAG = "AudioRecorderPlugin"
        private const val MIN_PROGRESS_INTERVAL_MS = 50L
    }

    // ---------------------------------------------------------------- events

    private fun statusObject(): JSObject {
        val state = when {
            !isRecording -> "idle"
            pauseStartTime != null -> "paused"
            else -> "recording"
        }
        return JSObject().apply {
            put("state", state)
            put("durationMs", if (isRecording) elapsedMs() else 0L)
            put("outputPath", currentFilePath)
        }
    }

    private fun emitStateChange() = trigger("stateChange", statusObject())

    private fun elapsedMs(): Long = RecordingClock.elapsedMs(
        startedAt = recordingStartTime,
        now = SystemClock.elapsedRealtime(),
        pausedTotal = pausedDuration,
        pausedAt = pauseStartTime
    )

    // ---------------------------------------------------------------- commands

    /** Queues a command body, failing cleanly once the plugin is torn down. */
    private fun onWorker(invoke: Invoke, body: () -> Unit) {
        try {
            worker.execute(body)
        } catch (e: RejectedExecutionException) {
            invoke.reject("The recorder is shutting down", ErrorCodes.RECORDING_ERROR)
        }
    }

    @Command
    fun startRecording(invoke: Invoke) {
        val config = invoke.parseArgs(RecordingConfigArgs::class.java)
        onWorker(invoke) {
            if (isRecording) {
                invoke.reject("Already recording", ErrorCodes.ALREADY_RECORDING)
                return@onWorker
            }
            if (!isMicrophoneGranted()) {
                // Deliberately does not prompt: the dialog belongs to a user
                // action, and a prompt raised here would resolve long after
                // this call already failed.
                invoke.reject(
                    "Microphone permission required — call requestPermission() first",
                    ErrorCodes.PERMISSION_DENIED
                )
                return@onWorker
            }

            try {
                startInternal(config)
                emitStateChange()
                invoke.resolve()
            } catch (e: Exception) {
                Log.e(TAG, "Failed to start recording: ${e.message}", e)
                currentFilePath?.let { File(it).delete() }
                cleanup()
                invoke.reject(
                    "Failed to start recording: ${e.message}",
                    ErrorCodes.RECORDING_ERROR,
                    e
                )
            }
        }
    }

    private fun startInternal(config: RecordingConfigArgs) {
        currentSampleRate = AudioQualityPreset.sampleRate(config.quality)
        currentChannels = AudioQualityPreset.channels(config.quality)

        // Always the cache directory: an app-supplied directory may well be
        // read-only for this process, and the real path is reported back in
        // the result either way.
        val baseName = OutputNaming.baseName(config.outputPath, System.currentTimeMillis())
        val filePath = File(activity.cacheDir, "$baseName.m4a").absolutePath
        currentFilePath = filePath

        audioFocus.acquire()

        val recorder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            MediaRecorder(activity)
        } else {
            @Suppress("DEPRECATION")
            MediaRecorder()
        }
        mediaRecorder = recorder

        recorder.setAudioSource(MediaRecorder.AudioSource.MIC)
        recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4)
        recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
        recorder.setAudioSamplingRate(currentSampleRate)
        recorder.setAudioEncodingBitRate(AudioQualityPreset.bitRate(config.quality))
        recorder.setAudioChannels(currentChannels)
        recorder.setOutputFile(filePath)
        // Delivered on the main thread; the state it touches belongs to the worker.
        recorder.setOnErrorListener { source, what, extra ->
            runCatching {
                worker.execute {
                    if (source === mediaRecorder) {
                        endOnItsOwn("the system recorder failed ($what, $extra)")
                    }
                }
            }
        }
        recorder.prepare()
        recorder.start()

        isRecording = true
        pauseStartTime = null
        recordingStartTime = SystemClock.elapsedRealtime()
        pausedDuration = 0
        maxDurationMs = config.maxDuration * 1000L
        uncollected = null

        Log.i(TAG, "Recording to $filePath (${currentSampleRate}Hz, $currentChannels ch)")

        armMaxDuration()
        if (config.progressInterval > 0) {
            val interval = config.progressInterval.toLong().coerceAtLeast(MIN_PROGRESS_INTERVAL_MS)
            progressTask = worker.scheduleWithFixedDelay(
                { emitProgress() },
                interval,
                interval,
                TimeUnit.MILLISECONDS
            )
        }
    }

    /** Schedules the auto-stop for whatever is left of `maxDuration`. */
    private fun armMaxDuration() {
        if (maxDurationMs <= 0) return
        val remaining = (maxDurationMs - elapsedMs()).coerceAtLeast(0)
        maxDurationTask = worker.schedule({ endOnItsOwn() }, remaining, TimeUnit.MILLISECONDS)
    }

    private fun emitProgress() {
        if (!isRecording) return
        val amplitude = if (pauseStartTime != null) {
            0
        } else {
            runCatching { mediaRecorder?.maxAmplitude }.getOrNull() ?: 0
        }
        trigger("progress", JSObject().apply {
            put("durationMs", elapsedMs())
            put("peak", amplitude.coerceIn(0, 32767) / 32767.0)
        })
    }

    /**
     * Ends a recording nobody called `stopRecording()` on: `maxDuration` was
     * reached, or capture broke down with [failure]. Runs on the worker
     * thread, so it can never overlap a manual stop.
     */
    private fun endOnItsOwn(failure: String? = null) {
        if (!isRecording) return

        val outcome = runCatching { stopInternal() }
        emitStateChange()

        val reason = failure ?: outcome.exceptionOrNull()?.let { it.message ?: it.toString() }
        if (reason == null) {
            val result = outcome.getOrThrow()
            uncollected = { it.resolve(result) }
            trigger("finished", result)
        } else {
            val message = "Recording incomplete: $reason"
            Log.e(TAG, message)
            uncollected = { it.reject(message, ErrorCodes.CAPTURE_FAILED) }
            trigger("error", JSObject().apply {
                put("code", ErrorCodes.CAPTURE_FAILED)
                put("message", message)
            })
        }
    }

    @Command
    fun stopRecording(invoke: Invoke) {
        onWorker(invoke) {
            if (!isRecording) {
                val settle = uncollected
                uncollected = null
                if (settle != null) {
                    settle(invoke)
                } else {
                    invoke.reject("Not recording", ErrorCodes.NOT_RECORDING)
                }
                return@onWorker
            }

            try {
                val result = stopInternal()
                emitStateChange()
                trigger("finished", result)
                invoke.resolve(result)
            } catch (e: Exception) {
                Log.e(TAG, "Failed to stop recording: ${e.message}", e)
                emitStateChange()
                invoke.reject(
                    "Failed to stop recording: ${e.message}",
                    ErrorCodes.CAPTURE_FAILED,
                    e
                )
            }
        }
    }

    /** Finalizes the file and returns to idle, whether or not that succeeds. */
    private fun stopInternal(): JSObject {
        val filePath = checkNotNull(currentFilePath) { "no output file" }
        val elapsed = elapsedMs()
        try {
            // Throws when nothing was captured yet, leaving an unusable file.
            mediaRecorder?.stop()
        } catch (e: RuntimeException) {
            File(filePath).delete()
            throw IllegalStateException("no audio was captured", e)
        } finally {
            cleanup()
        }

        // The file is the authority: the clock also counts the moments the
        // hardware takes to start, and to start again after a pause.
        val durationMs = fileDurationMs(filePath) ?: elapsed
        val fileSize = File(filePath).length()
        Log.i(TAG, "Stopped recording: $filePath (${durationMs}ms, $fileSize bytes)")
        return JSObject().apply {
            put("filePath", filePath)
            put("durationMs", durationMs)
            put("fileSize", fileSize)
            put("sampleRate", currentSampleRate)
            put("channels", currentChannels)
        }
    }

    private fun fileDurationMs(path: String): Long? = runCatching {
        val retriever = MediaMetadataRetriever()
        try {
            retriever.setDataSource(path)
            retriever.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)?.toLong()
        } finally {
            retriever.release()
        }
    }.getOrNull()

    @Command
    fun pauseRecording(invoke: Invoke) = setPaused(invoke, true)

    @Command
    fun resumeRecording(invoke: Invoke) = setPaused(invoke, false)

    /** Idempotent, like the desktop implementation. */
    private fun setPaused(invoke: Invoke, paused: Boolean) {
        onWorker(invoke) {
            val recorder = mediaRecorder
            if (!isRecording || recorder == null) {
                invoke.reject("Not recording", ErrorCodes.NOT_RECORDING)
                return@onWorker
            }
            val pausedAt = pauseStartTime
            if (paused == (pausedAt != null)) {
                invoke.resolve()
                return@onWorker
            }
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) {
                invoke.reject(
                    "Pause and resume require Android 7.0 (API 24) or newer",
                    ErrorCodes.NOT_SUPPORTED
                )
                return@onWorker
            }

            try {
                val now = SystemClock.elapsedRealtime()
                if (pausedAt == null) {
                    recorder.pause()
                    pauseStartTime = now
                    maxDurationTask?.cancel(false)
                } else {
                    recorder.resume()
                    pausedDuration += now - pausedAt
                    pauseStartTime = null
                    armMaxDuration()
                }
                emitStateChange()
                invoke.resolve()
            } catch (e: IllegalStateException) {
                val action = if (paused) "pause" else "resume"
                Log.e(TAG, "Failed to $action: ${e.message}", e)
                invoke.reject("Failed to $action: ${e.message}", ErrorCodes.RECORDING_ERROR, e)
            }
        }
    }

    @Command
    fun getStatus(invoke: Invoke) {
        onWorker(invoke) { invoke.resolve(statusObject()) }
    }

    @Command
    fun getDevices(invoke: Invoke) {
        onWorker(invoke) {
            val devices = JSArray()
            for (input in AudioInputs.list(activity)) {
                devices.put(JSObject().apply {
                    put("id", input.id)
                    put("name", input.name)
                    put("isDefault", input.isDefault)
                })
            }
            invoke.resolve(JSObject().apply { put("devices", devices) })
        }
    }

    // ---------------------------------------------------------------- permission

    private fun isMicrophoneGranted() =
        getPermissionState("microphone") == PermissionState.GRANTED

    @Command
    fun checkPermission(invoke: Invoke) {
        val state = getPermissionState("microphone")
        invoke.resolve(JSObject().apply {
            put("granted", state == PermissionState.GRANTED)
            // Tauri remembers a permanent refusal, which Android itself cannot
            // tell apart from a prompt that was never shown.
            put(
                "canRequest",
                state == PermissionState.PROMPT || state == PermissionState.PROMPT_WITH_RATIONALE
            )
        })
    }

    @Command
    fun requestPermission(invoke: Invoke) {
        if (isMicrophoneGranted()) {
            checkPermission(invoke)
        } else {
            requestPermissionForAlias("microphone", invoke, "permissionCallback")
        }
    }

    @PermissionCallback
    fun permissionCallback(invoke: Invoke) = checkPermission(invoke)

    // ---------------------------------------------------------------- teardown

    private fun cleanup() {
        maxDurationTask?.cancel(false)
        maxDurationTask = null
        progressTask?.cancel(false)
        progressTask = null
        audioFocus.release()
        isRecording = false
        pauseStartTime = null
        currentFilePath = null
        mediaRecorder?.release()
        mediaRecorder = null
    }

    override fun onDestroy(activity: androidx.appcompat.app.AppCompatActivity) {
        // Finalizes a recording in progress; without `stop()` an MPEG-4 file
        // never gets its index and cannot be played.
        worker.execute { if (isRecording) runCatching { stopInternal() } }
        worker.shutdown()
    }
}
