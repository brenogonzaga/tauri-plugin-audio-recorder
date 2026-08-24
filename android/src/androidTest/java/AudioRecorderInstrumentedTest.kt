package com.audio_recorder

import android.Manifest
import android.content.pm.PackageManager
import android.media.MediaRecorder
import android.os.Build
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File

/** Checks the parts that only exist on a real Android runtime. */
@RunWith(AndroidJUnit4::class)
class AudioRecorderInstrumentedTest {

    @Test
    fun plugin_manifest_contributes_the_record_audio_permission() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val info = context.packageManager.getPackageInfo(
            context.packageName,
            PackageManager.GET_PERMISSIONS
        )
        assertNotNull("no permissions declared at all", info.requestedPermissions)
        assertTrue(
            "the plugin manifest must merge RECORD_AUDIO into the host app",
            info.requestedPermissions!!.contains(Manifest.permission.RECORD_AUDIO)
        )
    }

    @Test
    fun a_recorder_configured_from_the_presets_prepares_successfully() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val output = File(context.cacheDir, "instrumented-probe.m4a")

        val recorder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            MediaRecorder(context)
        } else {
            @Suppress("DEPRECATION")
            MediaRecorder()
        }

        try {
            recorder.setAudioSource(MediaRecorder.AudioSource.MIC)
            recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4)
            recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
            recorder.setAudioSamplingRate(AudioQualityPreset.sampleRate("medium"))
            recorder.setAudioChannels(AudioQualityPreset.channels("medium"))
            recorder.setOutputFile(output.absolutePath)
            // Throws if the device rejects the preset combination.
            recorder.prepare()
        } finally {
            recorder.release()
            output.delete()
        }
    }

    @Test
    fun recordings_land_in_a_writable_directory() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val name = OutputNaming.baseName("/not/writable/from/here/take-1.m4a", 0)
        assertEquals("take-1", name)

        val file = File(context.cacheDir, "$name.m4a")
        assertTrue("the cache directory must be writable", file.createNewFile() || file.exists())
        file.delete()
    }
}
