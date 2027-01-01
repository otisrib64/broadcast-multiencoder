/* Encodes raw f32le stereo 48 kHz sound with the AAC encoder of FFmpeg, as the engine does.
 * Prints CPU time per frame and a hash of every encoded byte. Built by aac_identical.sh. */
#include <libavcodec/avcodec.h>
#include <libavutil/channel_layout.h>
#include <libavutil/cpu.h>
#include <libavutil/opt.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

#define FRAME 1024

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
        fprintf(stderr, "usage: %s SOUND.f32 BITS_PER_SECOND [CPU_FLAGS]\n", argv[0]);
        return 2;
    }
    if (argc > 3) // 0 stands for a processor without any extension
        av_force_cpu_flags(strtol(argv[3], NULL, 0));
    FILE *file = fopen(argv[1], "rb");
    AVCodecContext *encoder = avcodec_alloc_context3(avcodec_find_encoder_by_name("aac"));
    AVFrame *frame = av_frame_alloc();
    AVPacket *packet = av_packet_alloc();
    if (!file || !encoder || !frame || !packet)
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
    while (fread(samples, sizeof(samples), 1, file) == 1) {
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
