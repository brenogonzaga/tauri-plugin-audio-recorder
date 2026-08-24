package com.audio_recorder

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaRecorder
import android.os.Build
import android.util.Log
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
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
    var format: String = "wav"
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

    private var mediaRecorder: MediaRecorder? = null
    private var currentFilePath: String? = null
    private var recordingStartTime: Long = 0
    private var pausedDuration: Long = 0
    private var pauseStartTime: Long? = null
    private var isRecording: Boolean = false
    private var currentSampleRate: Int = 44100
    private var currentChannels: Int = 1
    private var maxDurationTask: ScheduledFuture<*>? = null
    private var progressTask: ScheduledFuture<*>? = null

    /**
     * Result of a recording that stopped on its own (`maxDuration`), kept for
     * the next `stopRecording()` so the file is never orphaned.
     */
    private var pendingResult: JSObject? = null

    private var audioManager: AudioManager? = null
    private var audioFocusRequest: AudioFocusRequest? = null
    private var hasAudioFocus: Boolean = false

    companion object {
        private const val TAG = "AudioRecorderPlugin"
        private const val MIN_PROGRESS_INTERVAL_MS = 50L
        private const val AAC_BITRATE = 128000
    }

    init {
        audioManager = activity.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
    }

    // ---------------------------------------------------------------- audio focus

    private fun requestAudioFocus(): Boolean {
        if (hasAudioFocus) return true

        val result = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val focusRequest =
                AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE)
                    .setAudioAttributes(
                        AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                            .build()
                    )
                    .setOnAudioFocusChangeListener { focusChange ->
                        Log.d(TAG, "Audio focus changed: $focusChange")
                    }
                    .build()
            audioFocusRequest = focusRequest
            audioManager?.requestAudioFocus(focusRequest)
        } else {
            @Suppress("DEPRECATION")
            audioManager?.requestAudioFocus(
                null,
                AudioManager.STREAM_MUSIC,
                AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE
            )
        }

        hasAudioFocus = result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
        if (!hasAudioFocus) {
            Log.w(TAG, "Could not obtain audio focus for recording")
        }
        return hasAudioFocus
    }

    private fun releaseAudioFocus() {
        if (!hasAudioFocus) return

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            audioFocusRequest?.let { audioManager?.abandonAudioFocusRequest(it) }
        } else {
            @Suppress("DEPRECATION")
            audioManager?.abandonAudioFocus(null)
        }
        hasAudioFocus = false
        audioFocusRequest = null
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

    private fun emitError(code: String, message: String) {
        trigger("error", JSObject().apply {
            put("code", code)
            put("message", message)
        })
    }

    private fun elapsedMs(): Long = RecordingClock.elapsedMs(
        startedAt = recordingStartTime,
        now = System.currentTimeMillis(),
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
            val granted = ContextCompat.checkSelfPermission(
                activity,
                Manifest.permission.RECORD_AUDIO
            ) == PackageManager.PERMISSION_GRANTED

            if (!granted) {
                // Deliberately does not prompt: the dialog belongs to a user
                // action, and a prompt raised here would resolve long after
                // this call already failed.
                invoke.reject(
                    "Microphone permission required — call requestPermission() first",
                    ErrorCodes.PERMISSION_DENIED
                )
                return@onWorker
            }

            if (isRecording) {
                invoke.reject("Already recording", ErrorCodes.ALREADY_RECORDING)
                return@onWorker
            }

            try {
                startInternal(config)
                emitStateChange()
                invoke.resolve()
            } catch (e: Exception) {
                Log.e(TAG, "Failed to start recording: ${e.message}", e)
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

        requestAudioFocus()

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
        recorder.setAudioEncodingBitRate(AAC_BITRATE)
        recorder.setAudioChannels(currentChannels)
        recorder.setOutputFile(filePath)
        recorder.prepare()
        recorder.start()

        isRecording = true
        pauseStartTime = null
        recordingStartTime = System.currentTimeMillis()
        pausedDuration = 0
        pendingResult = null

        Log.i(
            TAG,
            "Recording to $filePath (${currentSampleRate}Hz, $currentChannels ch)"
        )

        if (config.maxDuration > 0) {
            maxDurationTask = worker.schedule(
                { autoStop() },
                config.maxDuration.toLong(),
                TimeUnit.SECONDS
            )
        }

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

    private fun emitProgress() {
        if (!isRecording) return
        val amplitude = if (pauseStartTime != null) {
            0
        } else {
            try {
                mediaRecorder?.maxAmplitude ?: 0
            } catch (e: IllegalStateException) {
                0
            }
        }
        trigger("progress", JSObject().apply {
            put("durationMs", elapsedMs())
            put("peak", amplitude.coerceIn(0, 32767) / 32767.0)
        })
    }

    /** Runs on the worker thread, so it can never overlap a manual stop. */
    private fun autoStop() {
        if (!isRecording) return
        try {
            val result = stopInternal()
            if (result != null) {
                pendingResult = result
                trigger("finished", result)
            }
        } catch (e: Exception) {
            Log.e(TAG, "Auto-stop failed: ${e.message}", e)
            emitError(ErrorCodes.CAPTURE_FAILED, "Auto-stop failed: ${e.message}")
        }
        emitStateChange()
    }

    @Command
    fun stopRecording(invoke: Invoke) {
        onWorker(invoke) {
            if (!isRecording) {
                // A `maxDuration` limit may have ended the recording already;
                // its result is still owed to the caller.
                val pending = pendingResult
                if (pending != null) {
                    pendingResult = null
                    invoke.resolve(pending)
                } else {
                    invoke.reject("Not recording", ErrorCodes.NOT_RECORDING)
                }
                return@onWorker
            }

            try {
                val result = stopInternal()
                emitStateChange()
                if (result != null) {
                    trigger("finished", result)
                    invoke.resolve(result)
                } else {
                    invoke.reject("Failed to stop recording", ErrorCodes.CAPTURE_FAILED)
                }
            } catch (e: Exception) {
                Log.e(TAG, "Failed to stop recording: ${e.message}", e)
                cleanup()
                emitStateChange()
                invoke.reject(
                    "Failed to stop recording: ${e.message}",
                    ErrorCodes.CAPTURE_FAILED,
                    e
                )
            }
        }
    }

    private fun stopInternal(): JSObject? {
        cancelTimers()
        releaseAudioFocus()

        val filePath = currentFilePath ?: return null
        val durationMs = elapsedMs()

        try {
            mediaRecorder?.apply {
                stop()
                release()
            }
        } finally {
            mediaRecorder = null
        }

        val file = File(filePath)
        val fileSize = if (file.exists()) file.length() else 0L
        if (fileSize == 0L) {
            Log.w(TAG, "Recording file is empty: $filePath")
        }

        val result = JSObject().apply {
            put("filePath", filePath)
            put("durationMs", durationMs)
            put("fileSize", fileSize)
            put("sampleRate", currentSampleRate)
            put("channels", currentChannels)
        }

        Log.i(TAG, "Stopped recording: $filePath (${durationMs}ms, $fileSize bytes)")
        cleanup()
        return result
    }

    @Command
    fun pauseRecording(invoke: Invoke) {
        onWorker(invoke) {
            if (!isRecording) {
                invoke.reject("Not recording", ErrorCodes.NOT_RECORDING)
                return@onWorker
            }
            if (pauseStartTime != null) {
                // Idempotent, like the desktop implementation.
                invoke.resolve()
                return@onWorker
            }
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) {
                invoke.reject(
                    "Pause requires Android 7.0 (API 24) or newer",
                    ErrorCodes.NOT_SUPPORTED
                )
                return@onWorker
            }

            try {
                mediaRecorder?.pause()
                pauseStartTime = System.currentTimeMillis()
                emitStateChange()
                invoke.resolve()
            } catch (e: Exception) {
                Log.e(TAG, "Failed to pause: ${e.message}", e)
                invoke.reject("Failed to pause: ${e.message}", ErrorCodes.RECORDING_ERROR, e)
            }
        }
    }

    @Command
    fun resumeRecording(invoke: Invoke) {
        onWorker(invoke) {
            if (!isRecording) {
                invoke.reject("Not recording", ErrorCodes.NOT_RECORDING)
                return@onWorker
            }
            val pausedAt = pauseStartTime
            if (pausedAt == null) {
                invoke.resolve()
                return@onWorker
            }
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N) {
                invoke.reject(
                    "Resume requires Android 7.0 (API 24) or newer",
                    ErrorCodes.NOT_SUPPORTED
                )
                return@onWorker
            }

            try {
                mediaRecorder?.resume()
                pausedDuration += System.currentTimeMillis() - pausedAt
                pauseStartTime = null
                emitStateChange()
                invoke.resolve()
            } catch (e: Exception) {
                Log.e(TAG, "Failed to resume: ${e.message}", e)
                invoke.reject("Failed to resume: ${e.message}", ErrorCodes.RECORDING_ERROR, e)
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
            val devicesArray = JSArray()
            val manager = audioManager

            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M && manager != null) {
                for (device in manager.getDevices(AudioManager.GET_DEVICES_INPUTS)) {
                    devicesArray.put(JSObject().apply {
                        put("id", device.id.toString())
                        put("name", inputName(device))
                        put("isDefault", device.type == AudioDeviceInfo.TYPE_BUILTIN_MIC)
                    })
                }
            }

            if (devicesArray.length() == 0) {
                devicesArray.put(JSObject().apply {
                    put("id", "default")
                    put("name", "Default Microphone")
                    put("isDefault", true)
                })
            }

            invoke.resolve(JSObject().apply { put("devices", devicesArray) })
        }
    }

    private fun inputName(device: AudioDeviceInfo): String {
        val product = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            device.productName?.toString()?.trim().orEmpty()
        } else {
            ""
        }
        val kind = when (device.type) {
            AudioDeviceInfo.TYPE_BUILTIN_MIC -> "Built-in microphone"
            AudioDeviceInfo.TYPE_WIRED_HEADSET -> "Wired headset"
            AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> "Bluetooth headset"
            AudioDeviceInfo.TYPE_USB_DEVICE, AudioDeviceInfo.TYPE_USB_HEADSET -> "USB microphone"
            else -> "Microphone"
        }
        return if (product.isEmpty() || product == kind) kind else "$kind ($product)"
    }

    @Command
    fun checkPermission(invoke: Invoke) {
        invoke.resolve(permissionStatus())
    }

    @Command
    fun requestPermission(invoke: Invoke) {
        val granted = ContextCompat.checkSelfPermission(
            activity,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED

        if (granted) {
            invoke.resolve(permissionStatus())
            return
        }

        requestPermissionForAlias("microphone", invoke, "permissionCallback")
    }

    @PermissionCallback
    fun permissionCallback(invoke: Invoke) {
        invoke.resolve(permissionStatus())
    }

    private fun permissionStatus(): JSObject {
        val granted = ContextCompat.checkSelfPermission(
            activity,
            Manifest.permission.RECORD_AUDIO
        ) == PackageManager.PERMISSION_GRANTED

        // shouldShowRequestPermissionRationale() is true only once the user has already
        // denied once but not permanently ("don't ask again" / 2nd+ denial on newer
        // Android). It's false both before the very first request and after a
        // permanent denial — Android has no API to tell those two apart — so treat
        // "granted, or Android says a rationale makes sense" as requestable.
        val canRequest = granted || ActivityCompat.shouldShowRequestPermissionRationale(
            activity,
            Manifest.permission.RECORD_AUDIO
        )

        return JSObject().apply {
            put("granted", granted)
            put("canRequest", canRequest)
        }
    }

    // ---------------------------------------------------------------- teardown

    private fun cancelTimers() {
        maxDurationTask?.cancel(false)
        maxDurationTask = null
        progressTask?.cancel(false)
        progressTask = null
    }

    private fun cleanup() {
        cancelTimers()
        releaseAudioFocus()
        isRecording = false
        pauseStartTime = null
        currentFilePath = null
        recordingStartTime = 0
        pausedDuration = 0
        try {
            mediaRecorder?.release()
        } catch (e: Exception) {
            Log.w(TAG, "Error releasing MediaRecorder during cleanup: ${e.message}")
        }
        mediaRecorder = null
    }

    override fun onDestroy(activity: androidx.appcompat.app.AppCompatActivity) {
        cancelTimers()
        try {
            mediaRecorder?.release()
        } catch (e: Exception) {
            Log.w(TAG, "Error releasing MediaRecorder on destroy: ${e.message}")
        }
        mediaRecorder = null
        worker.shutdownNow()
    }
}
