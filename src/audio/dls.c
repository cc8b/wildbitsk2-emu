/* Use Apple's GM bank through its native instrument. The bank uses DLS
 * envelope units that a generic SoundFont converter can misinterpret.
 * Render into the guest clock, never a second host audio device. */
#include <AudioToolbox/AudioToolbox.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    AudioUnit unit;
    AudioTimeStamp stamp;
} GM;

void k2_gm_delete(GM *gm)
{
    if (gm->unit) {
        AudioUnitUninitialize(gm->unit);
        AudioComponentInstanceDispose(gm->unit);
    }
    free(gm);
}

GM *k2_gm_new(const char *path, double rate)
{
    GM *gm = calloc(1, sizeof(*gm));
    if (!gm) return NULL;
    AudioComponentDescription description = {
        kAudioUnitType_MusicDevice, kAudioUnitSubType_DLSSynth,
        kAudioUnitManufacturer_Apple, 0, 0
    };
    AudioComponent component = AudioComponentFindNext(NULL, &description);
    if (!component || AudioComponentInstanceNew(component, &gm->unit)) goto fail;
    if (*path) {
        CFURLRef url = CFURLCreateFromFileSystemRepresentation(NULL,
                (const UInt8 *)path, strlen(path), false);
        if (!url) goto fail;
        OSStatus status = AudioUnitSetProperty(gm->unit, kMusicDeviceProperty_SoundBankURL,
                kAudioUnitScope_Global, 0, &url, sizeof(url));
        CFRelease(url);
        if (status) goto fail;
    }
    AudioStreamBasicDescription format = {
        .mSampleRate = rate,
        .mFormatID = kAudioFormatLinearPCM,
        .mFormatFlags = kAudioFormatFlagsNativeFloatPacked | kAudioFormatFlagIsNonInterleaved,
        .mBytesPerPacket = sizeof(float), .mFramesPerPacket = 1,
        .mBytesPerFrame = sizeof(float), .mChannelsPerFrame = 2, .mBitsPerChannel = 32
    };
    UInt32 reverb = 1;
    if (AudioUnitSetProperty(gm->unit, kAudioUnitProperty_StreamFormat,
            kAudioUnitScope_Output, 0, &format, sizeof(format)) ||
        AudioUnitSetProperty(gm->unit, kMusicDeviceProperty_UsesInternalReverb,
            kAudioUnitScope_Global, 0, &reverb, sizeof(reverb)) ||
        AudioUnitInitialize(gm->unit)) goto fail;
    gm->stamp.mFlags = kAudioTimeStampSampleTimeValid;
    return gm;
fail:
    k2_gm_delete(gm);
    return NULL;
}

void k2_gm_message(GM *gm, uint8_t status, uint8_t a, uint8_t b)
{
    MusicDeviceMIDIEvent(gm->unit, status, a, b, 0);
}

void k2_gm_render(GM *gm, float *output, int frames)
{
    struct { UInt32 count; AudioBuffer data[2]; } list;
    float left[frames], right[frames];
    list.count = 2;
    list.data[0] = (AudioBuffer){1, frames * sizeof(float), left};
    list.data[1] = (AudioBuffer){1, frames * sizeof(float), right};
    AudioUnitRenderActionFlags flags = 0;
    OSStatus status = AudioUnitRender(gm->unit, &flags, &gm->stamp, 0, frames,
                                      (AudioBufferList *)&list);
    gm->stamp.mSampleTime += frames;
    if (status || (flags & kAudioUnitRenderAction_OutputIsSilence)) {
        memset(output, 0, frames * 2 * sizeof(float));
        return;
    }
    for (int i = 0; i < frames; ++i) {
        output[2*i] = left[i];
        output[2*i+1] = right[i];
    }
}
