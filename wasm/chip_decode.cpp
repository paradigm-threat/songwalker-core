/* Browser SPC/NSF renderer: mute, accuracy, finite loop policy, configurable rate. */
#include "gme.h"

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

enum {
    DEFAULT_RATE = 44100,
    FADE_MS = 8000,
    LONG_MS = 240000,
    SCAN_CAP_MS = 600000,
    HARD_STOP_MS = 600000,
    STEP_MS = 16,
    MIN_LOOP_MS = 1000,
    CONFIRM_STEPS = 16,
    SILENCE_END_MS = 3000
};

struct Plan {
    uint32_t duration_ms;
    uint32_t fade_start_ms;
    uint32_t fade_ms;
};

static int g_sample_rate = DEFAULT_RATE;
static float* g_pcm = 0;
static int g_pcm_frames = 0;
static char g_voices[1024];

static int clamp_rate(int rate) {
    if (rate < 8000 || rate > 96000) return DEFAULT_RATE;
    return rate;
}

static Plan plan_play(uint32_t intro_ms, uint32_t loop_ms, int has_end, uint32_t natural_end_ms) {
    Plan plan;
    if (loop_ms == 0) {
        uint32_t end = has_end ? natural_end_ms : HARD_STOP_MS;
        if (end < 1) end = 1;
        uint32_t fade = has_end ? 0 : FADE_MS;
        if (!has_end) {
            uint32_t quarter = end / 4;
            if (fade > quarter) fade = quarter;
            if (fade < 1) fade = 1;
        }
        plan.duration_ms = end;
        plan.fade_ms = fade;
        plan.fade_start_ms = end - fade;
        return plan;
    }
    uint32_t pass = intro_ms + loop_ms;
    if (pass >= LONG_MS) {
        plan.duration_ms = pass;
        plan.fade_start_ms = pass;
        plan.fade_ms = 0;
        return plan;
    }
    uint32_t third = intro_ms + loop_ms * 3;
    uint32_t preferred_end = intro_ms + loop_ms * 2;
    uint32_t fade = FADE_MS;
    if (preferred_end - fade < pass) fade = preferred_end - pass;
    if (fade == 0) fade = 1;
    uint32_t fade_start = preferred_end - fade;
    if (fade_start < pass) fade_start = pass;
    uint32_t duration = fade_start + fade;
    if (duration > third - 1) duration = third - 1;
    if (duration < pass) duration = pass;
    plan.duration_ms = duration;
    plan.fade_start_ms = fade_start < duration ? fade_start : duration;
    plan.fade_ms = duration - plan.fade_start_ms;
    return plan;
}

static int peak(const short* samples, int count) {
    int best = 0;
    for (int i = 0; i < count; i++) {
        int v = samples[i] < 0 ? -samples[i] : samples[i];
        if (v > best) best = v;
    }
    return best;
}

static uint64_t state_hash(Music_Emu const* emu) {
    return gme_state_hash(emu);
}

static void detect_loop(Music_Emu* emu, uint32_t tagged_ms, uint32_t* intro_ms, uint32_t* loop_ms, int* has_end, uint32_t* end_ms) {
    const int step_frames = g_sample_rate * STEP_MS / 1000;
    short* buf = (short*)malloc((size_t)step_frames * 2 * sizeof(short));
    uint64_t* hashes = 0;
    int hash_count = 0;
    int hash_cap = 0;
    int heard = 0;
    uint32_t silent_ms = 0;
    uint32_t elapsed = 0;
    uint32_t scan_cap = tagged_ms > 0 ? tagged_ms + 15000 : SCAN_CAP_MS;
    if (scan_cap > SCAN_CAP_MS) scan_cap = SCAN_CAP_MS;
    *intro_ms = 0;
    *loop_ms = 0;
    *has_end = 0;
    *end_ms = 0;
    if (!buf) return;

    while (elapsed < scan_cap) {
        if (gme_track_ended(emu)) {
            *has_end = 1;
            *end_ms = elapsed < 1 ? 1 : elapsed;
            break;
        }
        if (gme_play(emu, step_frames * 2, buf)) {
            *has_end = 1;
            *end_ms = elapsed < 1 ? 1 : elapsed;
            break;
        }
        int loud = peak(buf, step_frames * 2) > 180;
        if (loud) {
            heard = 1;
            silent_ms = 0;
        } else if (heard) {
            silent_ms += STEP_MS;
            if (silent_ms >= SILENCE_END_MS) {
                *has_end = 1;
                *end_ms = elapsed > silent_ms ? elapsed - silent_ms + STEP_MS : STEP_MS;
                break;
            }
        }
        if (hash_count == hash_cap) {
            int next = hash_cap ? hash_cap * 2 : 64;
            uint64_t* grown = (uint64_t*)realloc(hashes, (size_t)next * sizeof(uint64_t));
            if (!grown) break;
            hashes = grown;
            hash_cap = next;
        }
        hashes[hash_count++] = state_hash(emu);
        elapsed += STEP_MS;
        if (hash_count > CONFIRM_STEPS * 2 && heard) {
            int min_period = MIN_LOOP_MS / STEP_MS;
            int latest = hash_count - 1;
            for (int period = min_period; period <= latest / 2; period++) {
                int matched = 1;
                for (int k = 0; k < CONFIRM_STEPS; k++) {
                    if (hashes[latest - k] != hashes[latest - k - period]) {
                        matched = 0;
                        break;
                    }
                }
                if (matched) {
                    uint32_t found_loop = (uint32_t)period * STEP_MS;
                    uint32_t found_intro = (uint32_t)(latest + 1 - CONFIRM_STEPS - period) * STEP_MS;
                    uint32_t pass = found_intro + found_loop;
                    if (tagged_ms >= 30000 && pass * 3 < tagged_ms) continue;
                    *intro_ms = found_intro;
                    *loop_ms = found_loop;
                    free(buf);
                    free(hashes);
                    return;
                }
            }
        }
    }
    free(buf);
    free(hashes);
}

static Plan analyze(const uint8_t* bytes, int len, int track) {
    Plan fallback = plan_play(0, 0, 0, 0);
    Music_Emu* emu = 0;
    if (gme_open_data(bytes, len, &emu, g_sample_rate) || !emu) return fallback;
    gme_set_autoload_playback_limit(emu, 0);
    gme_ignore_silence(emu, 1);
    if (track < 0 || track >= gme_track_count(emu) || gme_start_track(emu, track)) {
        gme_delete(emu);
        return fallback;
    }
    gme_info_t* info = 0;
    Plan plan = fallback;
    if (!gme_track_info(emu, &info, track) && info) {
        if (info->loop_length > 0) {
            uint32_t intro = info->intro_length > 0 ? (uint32_t)info->intro_length : 0;
            plan = plan_play(intro, (uint32_t)info->loop_length, 0, 0);
        } else {
            uint32_t intro = 0, loop = 0, end = 0;
            int has_end = 0;
            uint32_t tagged = info->length > 0 ? (uint32_t)info->length : 0;
            detect_loop(emu, tagged, &intro, &loop, &has_end, &end);
            if (loop > 0) plan = plan_play(intro, loop, 0, 0);
            else if (has_end) plan = plan_play(0, 0, 1, end);
            else if (info->length > 0) plan = plan_play(0, 0, 1, (uint32_t)info->length);
            else plan = plan_play(0, 0, 0, 0);
        }
        gme_free_info(info);
    }
    gme_delete(emu);
    return plan;
}

extern "C" {

void* chip_alloc(int len) {
    return malloc((size_t)len);
}

void chip_dealloc(void* ptr, int len) {
    (void)len;
    free(ptr);
}

int chip_set_sample_rate(int rate) {
    g_sample_rate = clamp_rate(rate);
    return g_sample_rate;
}

int chip_sample_rate(void) {
    return g_sample_rate;
}

const char* chip_voice_names(const uint8_t* bytes, int len) {
    g_voices[0] = 0;
    Music_Emu* emu = 0;
    if (!bytes || len <= 0 || gme_open_data(bytes, len, &emu, g_sample_rate) || !emu) return g_voices;
    int count = gme_voice_count(emu);
    int used = 0;
    for (int i = 0; i < count; i++) {
        const char* name = gme_voice_name(emu, i);
        if (!name) name = "Voice";
        int n = (int)strlen(name);
        if (used + n + 2 >= (int)sizeof(g_voices)) break;
        if (used) g_voices[used++] = '\n';
        memcpy(g_voices + used, name, (size_t)n);
        used += n;
        g_voices[used] = 0;
    }
    gme_delete(emu);
    return g_voices;
}

static float* voice_peaks;
static unsigned voice_peak_count;

static int render_chip(const uint8_t* bytes, int len, int track, int mute_mask, int accuracy, int limit_ms, bool meter) {
    free(voice_peaks);
    voice_peaks = 0;
    voice_peak_count = 0;
    free(g_pcm);
    g_pcm = 0;
    g_pcm_frames = 0;
    if (!bytes || len <= 0) return 0;
    int zero = track > 0 ? track - 1 : 0;
    Plan plan = analyze(bytes, len, zero);
    if (limit_ms > 0 && (uint32_t)limit_ms < plan.duration_ms) {
        plan.duration_ms = (uint32_t)limit_ms;
        plan.fade_ms = 0;
        plan.fade_start_ms = plan.duration_ms;
    }
    Music_Emu* emu = 0;
    if (gme_open_data(bytes, len, &emu, g_sample_rate) || !emu) return 0;
    gme_set_autoload_playback_limit(emu, 0);
    gme_ignore_silence(emu, 1);
    gme_enable_accuracy(emu, accuracy ? 1 : 0);
    if (gme_start_track(emu, zero)) {
        gme_delete(emu);
        return 0;
    }
    gme_mute_voices(emu, mute_mask);
    int frames = (int)(((uint64_t)plan.duration_ms * (uint64_t)g_sample_rate) / 1000);
    if (frames < 1) frames = 1;
    short* raw = (short*)malloc((size_t)frames * 2 * sizeof(short));
    g_pcm = (float*)malloc((size_t)frames * 2 * sizeof(float));
    if (!raw || !g_pcm) {
        free(raw);
        free(g_pcm);
        g_pcm = 0;
        gme_delete(emu);
        return 0;
    }
    if (meter && gme_type(emu) == gme_spc_type) {
        const unsigned windows = plan.duration_ms / 20 + 4;
        voice_peaks = (float*)malloc((size_t)windows * 8 * sizeof(float));
        if (voice_peaks) gme_set_spc_voice_peaks(emu, voice_peaks, windows);
    }
    if (gme_play(emu, frames * 2, raw)) {
        free(raw);
        free(g_pcm);
        g_pcm = 0;
        gme_delete(emu);
        return 0;
    }
    uint64_t fade_start = (uint64_t)plan.fade_start_ms * (uint64_t)g_sample_rate / 1000;
    uint64_t fade_frames = (uint64_t)plan.fade_ms * (uint64_t)g_sample_rate / 1000;
    for (int frame = 0; frame < frames; frame++) {
        float left = raw[frame * 2] / 32768.0f;
        float right = raw[frame * 2 + 1] / 32768.0f;
        if (plan.fade_ms > 0 && (uint64_t)frame >= fade_start && fade_frames > 0) {
            uint64_t gone = (uint64_t)frame - fade_start;
            if (gone > fade_frames) gone = fade_frames;
            float gain = 1.0f - (float)gone / (float)fade_frames;
            left *= gain;
            right *= gain;
        }
        g_pcm[frame * 2] = left;
        g_pcm[frame * 2 + 1] = right;
    }
    free(raw);
    voice_peak_count = gme_spc_voice_peak_frames(emu);
    gme_delete(emu);
    g_pcm_frames = frames;
    return frames;
}

int chip_render(const uint8_t* bytes, int len, int track, int mute_mask, int accuracy, int limit_ms) {
    return render_chip(bytes, len, track, mute_mask, accuracy, limit_ms, false);
}

int chip_render_metered(const uint8_t* bytes, int len, int track, int mute_mask, int accuracy, int limit_ms) {
    return render_chip(bytes, len, track, mute_mask, accuracy, limit_ms, true);
}

const float* chip_voice_peak_ptr() { return voice_peaks; }
unsigned chip_voice_peak_count() { return voice_peak_count; }

float* chip_pcm_ptr(void) {
    return g_pcm;
}

int chip_pcm_frames(void) {
    return g_pcm_frames;
}

}
