/* The K2 has a DREAM SAM2695. Use the host's General MIDI instruments
 * for monitoring MIDI OUT without a proprietary wavetable or external I/O. */
#include <fluidsynth.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct {
    fluid_settings_t *settings;
    fluid_synth_t *synth;
    uint8_t msb[16], lsb[16];
} GM;

void k2_gm_delete(GM *gm)
{
    if (gm->synth) delete_fluid_synth(gm->synth);
    if (gm->settings) delete_fluid_settings(gm->settings);
    free(gm);
}

GM *k2_gm_new(const char *path, double rate)
{
    GM *gm = calloc(1, sizeof(*gm));
    if (!gm) return NULL;
    gm->settings = new_fluid_settings();
    if (!gm->settings) goto fail;
    fluid_settings_setnum(gm->settings, "synth.sample-rate", rate);
    fluid_settings_setnum(gm->settings, "synth.gain", 0.50);
    fluid_settings_setint(gm->settings, "synth.threadsafe-api", 0);
    gm->synth = new_fluid_synth(gm->settings);
    if (!gm->synth || fluid_synth_sfload(gm->synth, path, 1) < 0) goto fail;
    return gm;
fail:
    k2_gm_delete(gm);
    return NULL;
}

/* Handle DREAM effect selection and the GS release NRPN explicitly.
 * Room size and the mapping to SoundFont timecents are approximations. */
static void control(GM *gm, int ch, uint8_t cc, uint8_t value)
{
    fluid_synth_t *s = gm->synth;
    switch (cc) {
    case 99: gm->msb[ch] = value; break;
    case 98: gm->lsb[ch] = value; break;
    case 101: case 100: case 121:
        gm->msb[ch] = gm->lsb[ch] = 127;
        break;
    case 6:
        if (gm->msb[ch] == 1 && gm->lsb[ch] == 0x66) {
            fluid_synth_set_gen(s, ch, GEN_VOLENVRELEASE, (value - 64) * 75.0f);
            return;
        }
        if (gm->msb[ch] == 0x37 && gm->lsb[ch] == 0x5f) {
            fluid_synth_reverb_on(s, -1, !!(value & 0x20));
            fluid_synth_chorus_on(s, -1, !!(value & 0x10));
            return;
        }
        break;
    case 80:
        if (value <= 4) {
            fluid_synth_set_reverb_group_roomsize(s, -1, 0.22 + 0.10 * value);
            fluid_synth_set_reverb_group_damp(s, -1, 0.40);
            fluid_synth_set_reverb_group_level(s, -1, 0.62);
        }
        return;
    }
    fluid_synth_cc(s, ch, cc, value);
}

void k2_gm_message(GM *gm, uint8_t status, uint8_t a, uint8_t b)
{
    int ch = status & 15;
    fluid_synth_t *s = gm->synth;
    switch (status >> 4) {
    case 8: fluid_synth_noteoff(s, ch, a); break;
    case 9:
        if (b) fluid_synth_noteon(s, ch, a, b);
        else fluid_synth_noteoff(s, ch, a);
        break;
    case 10: fluid_synth_key_pressure(s, ch, a, b); break;
    case 11: control(gm, ch, a, b); break;
    case 12: fluid_synth_program_change(s, ch, a); break;
    case 13: fluid_synth_channel_pressure(s, ch, a); break;
    case 14: fluid_synth_pitch_bend(s, ch, a + 128 * b); break;
    case 15: if (status == 0xff) fluid_synth_system_reset(s); break;
    }
}

void k2_gm_render(GM *gm, float *output, int frames)
{
    fluid_synth_write_float(gm->synth, frames, output, 0, 2, output, 1, 2);
}
