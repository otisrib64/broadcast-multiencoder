/* Encodes raw f32le stereo 48 kHz sound with the AAC encoder of FFmpeg, as the engine does.
 * Prints CPU time per frame and a hash of every encoded byte. Built by aac_identical.sh. */
#include <libavcodec/avcodec.h>
#include <libavutil/channel_layout.h>
#include <libavutil/cpu.h>
#include <libavutil/opt.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

#define FRAME 1024
#define BURST_FRAMES 1400 // 30 s

/* Sound that changes all the time: noise, clicks, tones, square waves and silence in pieces of 2 to
 * 90 ms, from -100 to 0 dB, with another relation between left and right each time. Most frames
 * use short windows, in groups that differ. The same seed gives the same sound. */
typedef struct Bursts {
    unsigned long long state;
    int left, kind, sides, period, count;
    double gain, phase, step;
} Bursts;

static double random_unit(Bursts *b)
{
    b->state ^= b->state << 13;
    b->state ^= b->state >> 7;
    b->state ^= b->state << 17;
    return (b->state >> 11) * (1.0 / 9007199254740992.0);
}

static void next_sample(Bursts *b, float out[2])
{
    if (b->left-- <= 0) {
        b->left   = 100 + random_unit(b) * 4200;
        b->kind   = random_unit(b) * 5;
        b->sides  = random_unit(b) * 5;
        b->period = 1 + random_unit(b) * 2000;
        b->count  = 0;
        b->gain   = pow(10, (random_unit(b) < 0.5 ? -10 : -100) * random_unit(b) / 20);
        b->step   = 2 * M_PI * 20 * pow(1100, random_unit(b)) / 48000;
    }
    double noise = 2 * random_unit(b) - 1, other = 2 * random_unit(b) - 1, x = 0;
    switch (b->kind) {
    case 0: x = other = 0;                                   break;
    case 1: x = noise;                                       break;
    case 2: x = sin(b->phase += b->step);                    break;
    case 3: x = b->count++ % b->period == 0;                 break;
    case 4: x = b->count++ / (b->period / 2 + 1) & 1 ? 1 : -1; break;
    }
    const double right[5] = { x, -x, 0, other, x * 0.3 + other * 0.01 };
    out[0] = x * b->gain;
    out[1] = right[b->sides] * b->gain;
}

static double cpu_seconds(void)
{
    struct timespec t;
    clock_gettime(CLOCK_THREAD_CPUTIME_ID, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

static void hash_packets(AVCodecContext *encoder, AVPacket *packet, unsigned long long *hash)
{
    while (!avcodec_receive_packet(encoder, packet)) {
        for (int i = 0; i < packet->size; i++)
            *hash = (*hash ^ packet->data[i]) * 1099511628211ULL;
        *hash = (*hash ^ packet->pts) * 1099511628211ULL;
        av_packet_unref(packet);
    }
}

int main(int argc, char **argv)
{
    if (argc < 3) {
        fprintf(stderr, "usage: %s SOUND.f32|bursts:SEED BITS_PER_SECOND [CPU_FLAGS]\n", argv[0]);
        return 2;
    }
    if (argc > 3) // 0 stands for a processor without any extension
        av_force_cpu_flags(strtol(argv[3], NULL, 0));
    Bursts bursts = { 0 };
    FILE *file = NULL;
    if (sscanf(argv[1], "bursts:%llu", &bursts.state) != 1)
        file = fopen(argv[1], "rb");
    bursts.state *= 0x9E3779B97F4A7C15ULL;
    AVCodecContext *encoder = avcodec_alloc_context3(avcodec_find_encoder_by_name("aac"));
    AVFrame *frame = av_frame_alloc();
    AVPacket *packet = av_packet_alloc();
    if ((!file && !bursts.state) || !encoder || !frame || !packet)
        return 1;
    encoder->bit_rate    = atoi(argv[2]);
    encoder->sample_rate = 48000;
    encoder->sample_fmt  = AV_SAMPLE_FMT_FLTP;
    encoder->time_base   = (AVRational) { 1, 48000 };
    av_channel_layout_default(&encoder->ch_layout, 2);
    if (avcodec_open2(encoder, NULL, NULL) < 0)
        return 1;
    frame->nb_samples = FRAME;
    frame->format     = encoder->sample_fmt;
    av_channel_layout_copy(&frame->ch_layout, &encoder->ch_layout);
    if (av_frame_get_buffer(frame, 0) < 0)
        return 1;

    static float samples[FRAME][2];
    unsigned long long hash = 1469598103934665603ULL;
    long frames = 0;
    double spent = 0;
    while (file ? fread(samples, sizeof(samples), 1, file) == 1 : frames < BURST_FRAMES) {
        for (int i = 0; i < FRAME && !file; i++)
            next_sample(&bursts, samples[i]);
        av_frame_make_writable(frame);
        for (int i = 0; i < FRAME; i++)
            for (int channel = 0; channel < 2; channel++)
                ((float *) frame->data[channel])[i] = samples[i][channel];
        frame->pts = frames++ * FRAME;
        double start = cpu_seconds();
        avcodec_send_frame(encoder, frame);
        hash_packets(encoder, packet, &hash);
        spent += cpu_seconds() - start;
    }
    avcodec_send_frame(encoder, NULL);
    hash_packets(encoder, packet, &hash);
    printf("%016llx %.1f\n", hash, spent * 1e6 / (frames ? frames : 1));
    return !frames;
}
