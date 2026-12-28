/* Linux, live MPEG-TS on an inherited anonymous pipe only. No playback queue:
 * the SDL thread also demuxes, decodes and services events while waiting for IO. */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <linux/magic.h>
#ifdef __GLIBC__
#include <malloc.h>
#endif
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/vfs.h>
#include <unistd.h>

#include <SDL.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/cpu.h>
#include <libavutil/log.h>
#include <libavutil/mem.h>
#include <libavutil/pixdesc.h>
#include <libswscale/swscale.h>

enum {
    TS_SIZE = 188,
    IO_SIZE = 32 * 1024,
    MAX_PACKET = 4 * 1024 * 1024,
    MAX_WITHOUT_FRAME = 16 * 1024 * 1024,
    MAX_EDGE = 4096,
    MAX_PIXELS = 5 * 1024 * 1024,
    POLL_MS = 20
};

typedef struct {
    pid_t parent;
    enum { RUNNING, CLOSED, END_OF_PIPE, FAILED } stop;
    size_t ts_offset, without_frame;
    bool announced;
    SDL_Window *window;
    SDL_Surface *rgb;  /* only the latest converted picture, for expose/resize */
    SDL_Rect source;
    AVRational sar;
    struct SwsContext *scale;
} Player;

static volatile sig_atomic_t interrupted;

static void interrupt(int sig)
{
    (void)sig;
    interrupted = 1;
}

static bool prepare_process(void)
{
    struct stat st;
    struct statfs fs;
    int flags = fcntl(STDIN_FILENO, F_GETFL);
    if (flags < 0 || (flags & O_ACCMODE) != O_RDONLY ||
        fstat(STDIN_FILENO, &st) || !S_ISFIFO(st.st_mode) ||
        fstatfs(STDIN_FILENO, &fs) || fs.f_type != PIPEFS_MAGIC ||
        fcntl(STDIN_FILENO, F_SETFL, flags | O_NONBLOCK) < 0)
        return false;

    /* av_max_alloc bounds one allocation, not the decoder's reference frames,
     * parser state, shared libraries and SDL surfaces taken together. */
    struct rlimit limit;
    const rlim_t cap = 1024U * 1024 * 1024;
#ifdef __GLIBC__
    /* Graphics driver threads can otherwise reserve a large arena each. */
    mallopt(M_ARENA_MAX, 1);
#endif
    if (prctl(PR_SET_DUMPABLE, 0) || getrlimit(RLIMIT_AS, &limit))
        return false;
    if (limit.rlim_cur > cap) {
        limit.rlim_cur = cap;
        if (setrlimit(RLIMIT_AS, &limit))
            return false;
    }
    struct sigaction sa = { .sa_handler = interrupt };
    sigemptyset(&sa.sa_mask);
    return !sigaction(SIGTERM, &sa, NULL) && !sigaction(SIGINT, &sa, NULL) &&
           !sigaction(SIGHUP, &sa, NULL) && signal(SIGPIPE, SIG_IGN) != SIG_ERR;
}

static bool open_window(Player *p, bool test)
{
    /* Never select a remote X display, offscreen fallback or test driver in
     * production. SDL's local display connection is not a media source. */
    const char *display = getenv("DISPLAY");
    const char *wayland = getenv("WAYLAND_DISPLAY");
    bool local_x = display && *display == ':';
    const char *drivers = "dummy";
    if (!test) {
        if (wayland && *wayland)
            drivers = local_x ? "wayland,x11" : "wayland";
        else if (local_x)
            drivers = "x11";
        else
            return false;
    }
    if (!SDL_SetHintWithPriority(SDL_HINT_VIDEODRIVER, drivers, SDL_HINT_OVERRIDE) ||
        !SDL_SetHintWithPriority(SDL_HINT_NO_SIGNAL_HANDLERS, "1", SDL_HINT_OVERRIDE) ||
        !SDL_SetHintWithPriority(SDL_HINT_VIDEO_WAYLAND_ALLOW_LIBDECOR, "0", SDL_HINT_OVERRIDE) ||
        SDL_Init(SDL_INIT_VIDEO) < 0)
        return false;
    const char *driver = SDL_GetCurrentVideoDriver();
    if (!driver || (test ? strcmp(driver, "dummy") != 0 :
                    (strcmp(driver, "wayland") && strcmp(driver, "x11"))))
        return false;
    /* SDL's Wayland backend requires a texture-backed window surface. */
    const char *accel = !strcmp(driver, "wayland") ? "1" : "0";
    if (!SDL_SetHintWithPriority(SDL_HINT_FRAMEBUFFER_ACCELERATION, accel, SDL_HINT_OVERRIDE))
        return false;
    SDL_StopTextInput();
    SDL_EventState(SDL_DROPFILE, SDL_DISABLE);
    SDL_EventState(SDL_DROPTEXT, SDL_DISABLE);
    p->window = SDL_CreateWindow("妙享桌面 · 正在连接", SDL_WINDOWPOS_CENTERED, SDL_WINDOWPOS_CENTERED,
                                 960, 600, SDL_WINDOW_RESIZABLE);
    if (!p->window)
        return false;
    SDL_SetWindowMaximumSize(p->window, MAX_EDGE, MAX_EDGE);
    return true;
}

static bool draw(Player *p, bool blank)
{
    SDL_Surface *screen = SDL_GetWindowSurface(p->window);
    if (!screen || screen->w < 1 || screen->h < 1 || screen->w > MAX_EDGE || screen->h > MAX_EDGE ||
        SDL_FillRect(screen, NULL, SDL_MapRGB(screen->format, 0, 0, 0)) < 0)
        return false;
    if (!blank && p->rgb) {
        int64_t w = (int64_t)p->source.w * p->sar.num;
        int64_t h = (int64_t)p->source.h * p->sar.den;
        SDL_Rect dst = { 0, 0, screen->w, screen->h };
        if (dst.w * h > dst.h * w)
            dst.w = (int)((dst.h * w + h / 2) / h);
        else
            dst.h = (int)((dst.w * h + w / 2) / w);
        if (dst.w < 1 || dst.h < 1)
            return false;
        dst.x = (screen->w - dst.w) / 2;
        dst.y = (screen->h - dst.h) / 2;
        if (SDL_BlitScaled(p->rgb, &p->source, screen, &dst) < 0)
            return false;
    }
    /* Unlike SDL2's void SDL_RenderPresent, this reports update failures. */
    return SDL_UpdateWindowSurface(p->window) == 0;
}

static bool active(Player *p)
{
    if (p->stop != RUNNING)
        return false;
    /* Check the process, not the lifetime of the parent's spawning thread.
     * A leaked copy of the pipe's writer must not keep the window alive. */
    if (interrupted || getppid() != p->parent) {
        p->stop = CLOSED;
        return false;
    }
    bool redraw = false;
    SDL_Event e;
    while (SDL_PollEvent(&e)) {
        if (e.type == SDL_QUIT || (e.type == SDL_KEYDOWN && e.key.keysym.sym == SDLK_ESCAPE) ||
            (e.type == SDL_WINDOWEVENT && e.window.event == SDL_WINDOWEVENT_CLOSE)) {
            p->stop = CLOSED;
            return false;
        }
        if (e.type == SDL_WINDOWEVENT && (e.window.event == SDL_WINDOWEVENT_SIZE_CHANGED ||
                                          e.window.event == SDL_WINDOWEVENT_EXPOSED))
            redraw = true;
    }
    if (redraw && !draw(p, false))
        p->stop = FAILED;
    return p->stop == RUNNING;
}

static int read_pipe(void *opaque, uint8_t *buf, int size)
{
    Player *p = opaque;
    struct pollfd fd = { .fd = STDIN_FILENO, .events = POLLIN };
    while (active(p)) {
        int ready = poll(&fd, 1, POLL_MS);
        if (!ready || (ready < 0 && errno == EINTR))
            continue;
        if (ready < 0 || (fd.revents & (POLLERR | POLLNVAL)))
            break;
        /* POLLHUP may accompany the last readable bytes. */
        ssize_t n = read(fd.fd, buf, (size_t)(size < IO_SIZE ? size : IO_SIZE));
        if (n < 0 && (errno == EINTR || errno == EAGAIN))
            continue;
        if (!n && !p->ts_offset) {
            p->stop = END_OF_PIPE;
            return AVERROR_EOF;
        }
        if (n <= 0 || (p->without_frame += (size_t)n) > MAX_WITHOUT_FRAME)
            break;
        /* Only aligned 188-byte TS. Pipe reads may split any packet. */
        for (size_t i = (TS_SIZE - p->ts_offset) % TS_SIZE; i < (size_t)n; i += TS_SIZE) {
            if (buf[i] != 0x47) {
                p->stop = FAILED;
                return AVERROR_INVALIDDATA;
            }
        }
        p->ts_offset = (p->ts_offset + (size_t)n) % TS_SIZE;
        return (int)n;
    }
    if (p->stop == RUNNING)
        p->stop = FAILED;
    return AVERROR_EXIT;
}

static int deny_open(AVFormatContext *ctx, AVIOContext **io, const char *url,
                     int flags, AVDictionary **opts)
{
    (void)ctx; (void)io; (void)url; (void)flags; (void)opts;
    return AVERROR(EPERM);
}

static bool open_ts(AVFormatContext **ctx, AVIOContext *io)
{
    const AVInputFormat *ts = av_find_input_format("mpegts");
    AVFormatContext *s = *ctx = avformat_alloc_context();
    if (!ts || !s)
        return false;
    s->pb = io;
    s->flags |= AVFMT_FLAG_CUSTOM_IO | AVFMT_FLAG_NOBUFFER | AVFMT_FLAG_IGNIDX;
    s->io_open = deny_open;
    s->protocol_whitelist = av_strdup("");
    s->format_whitelist = av_strdup("mpegts");
    s->codec_whitelist = av_strdup("h264,hevc");
    s->probesize = 16 * TS_SIZE;
    s->max_probe_packets = 16;
    s->max_streams = 8;
    s->max_index_size = 64 * 1024;
    s->error_recognition = AV_EF_EXPLODE;
    /* No URL, auto-probe, find_stream_info or implicit decoder selection.
     * Discover streams as PAT/PMT and PES packets arrive. */
    return s->protocol_whitelist && s->format_whitelist && s->codec_whitelist &&
           avformat_open_input(ctx, NULL, ts, NULL) == 0;
}

static bool valid_size(int w, int h)
{
    return w > 0 && h > 0 && w <= MAX_EDGE && h <= MAX_EDGE && w * h <= MAX_PIXELS;
}

static enum AVPixelFormat software_format(AVCodecContext *ctx, const enum AVPixelFormat *formats)
{
    if (!valid_size(ctx->coded_width, ctx->coded_height))
        return AV_PIX_FMT_NONE;
    for (; *formats != AV_PIX_FMT_NONE; ++formats) {
        const AVPixFmtDescriptor *desc = av_pix_fmt_desc_get(*formats);
        if (desc && !(desc->flags & AV_PIX_FMT_FLAG_HWACCEL) && sws_isSupportedInput(*formats))
            return *formats;
    }
    return AV_PIX_FMT_NONE;
}

static AVCodecContext *open_decoder(const AVCodecParameters *par)
{
    const char *name = par->codec_id == AV_CODEC_ID_H264 ? "h264" :
                       par->codec_id == AV_CODEC_ID_HEVC ? "hevc" : NULL;
    const AVCodec *codec = name ? avcodec_find_decoder_by_name(name) : NULL;
    if (!codec || codec->id != par->codec_id)
        return NULL;
    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c)
        return NULL;
    c->max_pixels = MAX_PIXELS;
    c->thread_count = 1;
    c->thread_type = 0;
    c->get_format = software_format;
    c->err_recognition = AV_EF_EXPLODE | AV_EF_BITSTREAM | AV_EF_BUFFER;
    if (avcodec_parameters_to_context(c, par) < 0 || avcodec_open2(c, codec, NULL) < 0)
        avcodec_free_context(&c);
    return c;
}

static bool present(Player *p, const AVFrame *f)
{
    if (!valid_size(f->width, f->height) || (f->flags & AV_FRAME_FLAG_CORRUPT) || f->decode_error_flags)
        return false;
    if (!p->rgb || f->width != p->source.w || f->height != p->source.h) {
        SDL_FreeSurface(p->rgb);
        /* Padded rows for SIMD conversion; never blit the padding. */
        p->source = (SDL_Rect){ 0, 0, f->width, f->height };
        p->rgb = SDL_CreateRGBSurfaceWithFormat(0, (f->width + 15) & ~15, f->height,
                                                32, SDL_PIXELFORMAT_BGRA32);
        if (!p->rgb || SDL_SetSurfaceBlendMode(p->rgb, SDL_BLENDMODE_NONE) < 0)
            return false;
    }
    p->sar = f->sample_aspect_ratio;
    if (p->sar.num <= 0 || p->sar.den <= 0)
        p->sar = (AVRational){ 1, 1 };
    p->scale = sws_getCachedContext(p->scale, f->width, f->height, f->format,
                                    f->width, f->height, AV_PIX_FMT_BGRA, SWS_BILINEAR,
                                    NULL, NULL, NULL);
    const int *coeffs = sws_getCoefficients(f->colorspace == AVCOL_SPC_BT709 ? SWS_CS_ITU709 :
                                           f->colorspace == AVCOL_SPC_BT2020_NCL ? SWS_CS_BT2020 : SWS_CS_DEFAULT);
    const uint8_t *planes[4] = { f->data[0], f->data[1], f->data[2], f->data[3] };
    uint8_t *pixels[4] = { p->rgb->pixels };
    int pitch[4] = { p->rgb->pitch };
    if (!p->scale || sws_setColorspaceDetails(p->scale, coeffs, f->color_range == AVCOL_RANGE_JPEG,
                                               coeffs, 1, 0, 1 << 16, 1 << 16) < 0 ||
        sws_scale(p->scale, planes, f->linesize, 0, f->height, pixels, pitch) != f->height ||
        !active(p) || !draw(p, false))
        return false;
    if (!p->announced) {
        SDL_SetWindowTitle(p->window, "妙享桌面");
        if (fputs("FIRST_FRAME\n", stdout) == EOF || fflush(stdout) != 0)
            return false;
        p->announced = true;
    }
    p->without_frame = 0;
    return true;
}

static void play(Player *p, bool prepare)
{
    AVFormatContext *ts = NULL;
    AVCodecContext *decoder = NULL;
    AVFrame *frame = av_frame_alloc();
    AVPacket *packet = av_packet_alloc();
    int video = -1;
    uint8_t *buf = av_malloc(IO_SIZE);
    AVIOContext *io = buf ? avio_alloc_context(buf, IO_SIZE, 0, p, read_pipe, NULL, NULL) : NULL;
    if (!io)
        av_free(buf);
    if (!io || !frame || !packet || !draw(p, true) || !active(p))
        goto done;
    /* Opt-in launch handshake, before avformat_open_input can wait for TS. */
    if (prepare && (fputs("READY\n", stdout) == EOF || fflush(stdout) != 0))
        goto done;
    if (!open_ts(&ts, io))
        goto done;
    while (active(p) && av_read_frame(ts, packet) == 0 && active(p)) {
        if ((packet->flags & AV_PKT_FLAG_CORRUPT) || packet->size > MAX_PACKET)
            break;
        AVStream *stream = ts->streams[packet->stream_index];
        if (video < 0 && stream->codecpar->codec_type == AVMEDIA_TYPE_VIDEO) {
            decoder = open_decoder(stream->codecpar);
            if (!decoder)
                break;
            video = packet->stream_index;
        }
        if (packet->stream_index != video) {
            stream->discard = AVDISCARD_ALL;
        } else {
            if (stream->codecpar->codec_id != decoder->codec_id || avcodec_send_packet(decoder, packet) < 0)
                break;
            for (;;) {
                int ret = avcodec_receive_frame(decoder, frame);
                if (ret == AVERROR(EAGAIN))
                    break;
                if (ret < 0 || !present(p, frame))
                    goto done;
                av_frame_unref(frame);
            }
        }
        av_packet_unref(packet);
    }

done:
    /* Revocation/EOF is not a playback drain. Blank before freeing codecs. */
    draw(p, true);
    SDL_HideWindow(p->window);
    SDL_DestroyWindow(p->window);
    SDL_FreeSurface(p->rgb);
    sws_freeContext(p->scale);
    av_frame_free(&frame);
    av_packet_free(&packet);
    avcodec_free_context(&decoder);
    avformat_close_input(&ts);
    if (io)
        av_freep(&io->buffer);
    avio_context_free(&io);
}

int main(int argc, char **argv)
{
    bool test = argc == 2 && !strcmp(argv[1], "--headless-test");
    bool prepare = argc == 2 && !strcmp(argv[1], "--prepare");
    if (argc != 1 && !test && !prepare)
        return 2;
    Player p = { .parent = getppid() };
    if (p.parent <= 1 || !prepare_process())
        return 1;
    av_log_set_level(AV_LOG_QUIET);
    av_cpu_force_count(1);
    av_max_alloc(32 * 1024 * 1024);
    if (open_window(&p, test))
        play(&p, prepare);
    SDL_Quit();
    return p.stop == CLOSED || (p.stop == END_OF_PIPE && p.announced) ? 0 : 1;
}
