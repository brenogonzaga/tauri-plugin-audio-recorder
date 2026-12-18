package com.audio_recorder

import android.content.Context
import android.media.AudioDeviceInfo
import android.media.AudioManager
import android.os.Build

data class AudioInput(val id: String, val name: String, val isDefault: Boolean)

/** Lists the microphones the system knows about. */
object AudioInputs {
    fun list(context: Context): List<AudioInput> {
        val manager = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        val devices = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M && manager != null) {
            manager.getDevices(AudioManager.GET_DEVICES_INPUTS).toList()
        } else {
            emptyList()
        }
        // Phones expose several built-in microphones; only the first is what
        // an unrouted recording uses.
        val default = devices.firstOrNull { it.type == AudioDeviceInfo.TYPE_BUILTIN_MIC }

        return devices
            .map { AudioInput(it.id.toString(), nameOf(it), it === default) }
            .ifEmpty { listOf(AudioInput("default", "Default Microphone", true)) }
    }

    private fun nameOf(device: AudioDeviceInfo): String {
        val kind = when (device.type) {
            AudioDeviceInfo.TYPE_BUILTIN_MIC -> "Built-in microphone"
            AudioDeviceInfo.TYPE_WIRED_HEADSET -> "Wired headset"
            AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> "Bluetooth headset"
            AudioDeviceInfo.TYPE_USB_DEVICE, AudioDeviceInfo.TYPE_USB_HEADSET -> "USB microphone"
            else -> "Microphone"
        }
        val product = device.productName?.toString()?.trim().orEmpty()
        return if (product.isEmpty()) kind else "$kind ($product)"
    }
}
