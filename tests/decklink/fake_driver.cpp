// A stand-in for Blackmagic's libDeckLinkAPI.so, so the real GStreamer plugin captures without a card.
//
// It follows the DeckLink SDK manual, not a real card: a test that passes here still has to be
// repeated on hardware. Never install it on a machine that has the real driver.
//
//   FAKE_DECKLINK_CARD   duo_2, quad_2, 8k_pro, or sdi_4k
//   FAKE_DECKLINK_DIR    shared by every process that uses the "card". In it:
//     sdi<N>             the cable in connector N: "<mode> <state> [10bit]", for example "1080p5994 ok"
//                        ok, none (no signal), mute (picture without sound), dead (the capture stops
//                        without an error until the input is opened again)
//     mode<G>            mode of connector group G: "independent" (default) or "joined"
//   FAKE_DECKLINK_PPM    how fast the clock of the signal runs, in parts per million
//   FAKE_DECKLINK_CHANNELS  most audio channels the card takes, 16 by default
//   FAKE_DECKLINK_IDS    "reversed" gives the first sub-device the highest persistent ID

#include <fcntl.h>
#include <sys/file.h>
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <condition_variable>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <mutex>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

#include "DeckLinkAPI.h"

namespace {

constexpr int64_t kRate = 48000;
constexpr int64_t kSecond = 1000000000;
constexpr int64_t kBeepSamples = kRate * 40 / 1000;
// tests/media/channels.py
constexpr int kTones[16] = {211, 307, 401, 503, 601, 701, 809, 907, 1009, 1103, 1201, 1301, 1409, 1511, 1601, 1709};

struct Mode {
    const char* name;
    BMDDisplayMode id;
    int width, height;
    int64_t num, den;
    bool interlaced;
    bool is_uhd() const { return height > 1080; }
};

const Mode kModes[] = {
    {"ntsc", bmdModeNTSC, 720, 486, 30000, 1001, true},
    {"720p50", bmdModeHD720p50, 1280, 720, 50, 1, false},
    {"720p5994", bmdModeHD720p5994, 1280, 720, 60000, 1001, false},
    {"1080p2997", bmdModeHD1080p2997, 1920, 1080, 30000, 1001, false},
    {"1080p50", bmdModeHD1080p50, 1920, 1080, 50, 1, false},
    {"1080p5994", bmdModeHD1080p5994, 1920, 1080, 60000, 1001, false},
    {"1080p60", bmdModeHD1080p6000, 1920, 1080, 60, 1, false},
    {"1080i50", bmdModeHD1080i50, 1920, 1080, 25, 1, true},
    {"1080i5994", bmdModeHD1080i5994, 1920, 1080, 30000, 1001, true},
    {"2160p2997", bmdMode4K2160p2997, 3840, 2160, 30000, 1001, false},
    {"2160p5994", bmdMode4K2160p5994, 3840, 2160, 60000, 1001, false},
};

const Mode* find_mode(BMDDisplayMode id) {
    for (const Mode& mode : kModes)
        if (mode.id == id) return &mode;
    return nullptr;
}

struct Card {
    const char* name;
    const char* model;
    std::vector<int> connectors;  // of each sub-device, in SDK order
    int group_size;               // connectors that change mode together
    BMDProfileID independent;
    bool uhd;
};

const Card& card() {
    static const Card cards[] = {
        {"duo_2", "DeckLink Duo 2", {1, 3, 2, 4}, 2, bmdProfileTwoSubDevicesHalfDuplex, false},
        {"quad_2", "DeckLink Quad 2", {1, 3, 5, 7, 2, 4, 6, 8}, 2, bmdProfileTwoSubDevicesHalfDuplex, false},
        {"8k_pro", "DeckLink 8K Pro", {1, 3, 2, 4}, 4, bmdProfileFourSubDevicesHalfDuplex, true},
        {"sdi_4k", "DeckLink SDI 4K", {1}, 1, 0, true},
    };
    const char* wanted = getenv("FAKE_DECKLINK_CARD");
    for (const Card& each : cards)
        if (wanted && !strcmp(each.name, wanted)) return each;
    return cards[0];
}

int max_channels() {
    const char* most = getenv("FAKE_DECKLINK_CHANNELS");
    return most ? atoi(most) : 16;
}

std::string path(const std::string& name) {
    const char* dir = getenv("FAKE_DECKLINK_DIR");
    return std::string(dir ? dir : ".") + "/" + name;
}

std::string read_file(const std::string& name) {
    std::ifstream file(path(name));
    std::string text;
    std::getline(file, text);
    return text;
}

struct Cable {
    const Mode* mode = nullptr;
    std::string state = "none";
    bool ten_bit = false;
};

Cable read_cable(int connector) {
    std::istringstream line(read_file("sdi" + std::to_string(connector)));
    std::string mode, state, depth;
    line >> mode >> state >> depth;
    Cable cable;
    for (const Mode& each : kModes)
        if (mode == each.name) cable.mode = &each;
    if (cable.mode) cable.state = state;
    cable.ten_bit = depth == "10bit";
    return cable;
}

int64_t now_ns() {
    return std::chrono::duration_cast<std::chrono::nanoseconds>(std::chrono::steady_clock::now().time_since_epoch()).count();
}

template <class Interface>
class Counted : public Interface {
public:
    virtual ~Counted() = default;
    HRESULT QueryInterface(REFIID, void** out) override {
        *out = nullptr;
        return E_NOINTERFACE;
    }
    ULONG AddRef() override { return ++count_; }
    ULONG Release() override {
        const ULONG left = --count_;
        if (left == 0) delete this;
        return left;
    }

private:
    std::atomic<ULONG> count_{1};
};

class DisplayMode : public Counted<IDeckLinkDisplayMode> {
public:
    explicit DisplayMode(const Mode& mode) : mode_(mode) {}
    HRESULT GetName(const char** name) override { return *name = strdup(mode_.name), S_OK; }
    BMDDisplayMode GetDisplayMode() override { return mode_.id; }
    long GetWidth() override { return mode_.width; }
    long GetHeight() override { return mode_.height; }
    HRESULT GetFrameRate(BMDTimeValue* duration, BMDTimeScale* scale) override {
        return *duration = mode_.den, *scale = mode_.num, S_OK;
    }
    BMDFieldDominance GetFieldDominance() override {
        if (!mode_.interlaced) return bmdProgressiveFrame;
        return mode_.height == 486 ? bmdLowerFieldFirst : bmdUpperFieldFirst;
    }
    BMDDisplayModeFlags GetFlags() override {
        return mode_.height < 720 ? bmdDisplayModeColorspaceRec601 : bmdDisplayModeColorspaceRec709;
    }

private:
    const Mode& mode_;
};

class ModeIterator : public Counted<IDeckLinkDisplayModeIterator> {
public:
    HRESULT Next(IDeckLinkDisplayMode** out) override {
        while (next_ < std::size(kModes) && kModes[next_].is_uhd() && !card().uhd) next_++;
        if (next_ == std::size(kModes)) return *out = nullptr, S_FALSE;
        return *out = new DisplayMode(kModes[next_++]), S_OK;
    }

private:
    size_t next_ = 0;
};

class Frame : public Counted<IDeckLinkVideoInputFrame> {
public:
    Frame(const Mode& mode, BMDPixelFormat format, IDeckLinkMemoryAllocator* allocator) : mode_(mode), format_(format), allocator_(allocator) {
        allocator_->AddRef();
        allocator_->AllocateBuffer(uint32_t(GetRowBytes() * mode.height), &bytes_);
    }
    ~Frame() override {
        allocator_->ReleaseBuffer(bytes_);
        allocator_->Release();
    }
    long GetWidth() override { return mode_.width; }
    long GetHeight() override { return mode_.height; }
    long GetRowBytes() override {
        return format_ == bmdFormat10BitYUV ? (mode_.width + 47) / 48 * 128 : mode_.width * 2;
    }
    BMDPixelFormat GetPixelFormat() override { return format_; }
    BMDFrameFlags GetFlags() override { return has_signal ? bmdFrameFlagDefault : bmdFrameHasNoInputSource; }
    HRESULT GetBytes(void** out) override { return *out = bytes_, S_OK; }
    HRESULT GetTimecode(BMDTimecodeFormat, IDeckLinkTimecode** out) override { return *out = nullptr, S_FALSE; }
    HRESULT GetAncillaryData(IDeckLinkVideoFrameAncillary** out) override { return *out = nullptr, E_FAIL; }
    HRESULT GetStreamTime(BMDTimeValue* time, BMDTimeValue* duration, BMDTimeScale scale) override {
        *time = stream_frame * mode_.den * scale / mode_.num;
        *duration = (stream_frame + 1) * mode_.den * scale / mode_.num - *time;
        return S_OK;
    }
    HRESULT GetHardwareReferenceTimestamp(BMDTimeScale scale, BMDTimeValue* time, BMDTimeValue* duration) override {
        *time = int64_t(double(captured_at) * double(scale) / kSecond);
        *duration = mode_.den * scale / mode_.num;
        return S_OK;
    }

    /// A gray that tells the connector, a bar that moves once per field, and a white flash on every second.
    void paint(int connector, int64_t number, bool is_flash) {
        const int fields = mode_.interlaced ? 2 : 1;
        const int blocks = (mode_.width + 47) / 48;
        for (int row = 0; row < mode_.height; row++) {
            const int64_t field = number * fields + (mode_.interlaced ? row % 2 : 0);
            const int bar = int(field % blocks);
            for (int block = 0; block < blocks; block++) {
                const int luma = is_flash ? 235 : block == bar && row < mode_.height / 4 ? 200 : 40 + connector * 8;
                fill(row, block, luma);
            }
        }
    }

    bool has_signal = true;
    int64_t stream_frame = 0;
    int64_t captured_at = 0;

private:
    void fill(int row, int block, int luma) {
        auto* line = static_cast<uint8_t*>(bytes_) + long(row) * GetRowBytes();
        if (format_ == bmdFormat10BitYUV) {
            const uint32_t y = uint32_t(luma) * 4, c = 512;
            const uint32_t words[4] = {c | y << 10 | c << 20, y | c << 10 | y << 20, c | y << 10 | c << 20, y | c << 10 | y << 20};
            for (int group = 0; group < 8; group++) memcpy(line + block * 128 + group * 16, words, 16);
            return;
        }
        const int first = block * 48, last = std::min(first + 48, mode_.width);
        for (int x = first; x < last; x++) {
            line[x * 2] = 128;
            line[x * 2 + 1] = uint8_t(luma);
        }
    }

    const Mode& mode_;
    const BMDPixelFormat format_;
    IDeckLinkMemoryAllocator* allocator_;
    void* bytes_ = nullptr;
};

class Packet : public Counted<IDeckLinkAudioInputPacket> {
public:
    Packet(int64_t first, int64_t frames, int64_t packet_time) : first_(first), frames_(frames), time_(packet_time) {}
    long GetSampleFrameCount() override { return long(frames_); }
    HRESULT GetBytes(void** out) override { return *out = bytes_.data(), S_OK; }
    HRESULT GetPacketTime(BMDTimeValue* time, BMDTimeScale scale) override {
        return *time = time_ * scale / kRate, S_OK;
    }

    void fill(BMDAudioSampleType type, uint32_t channels, bool has_signal, const std::vector<int64_t>& beeps) {
        const size_t width = type == bmdAudioSampleType16bitInteger ? 2 : 4;
        bytes_.assign(size_t(frames_) * channels * width, 0);
        if (!has_signal) return;
        for (int64_t frame = 0; frame < frames_; frame++) {
            const int64_t at = first_ + frame;
            const bool is_beep = std::any_of(beeps.begin(), beeps.end(), [&](int64_t start) { return at >= start && at < start + kBeepSamples; });
            for (uint32_t channel = 0; channel < channels; channel++) {
                double level = 0.1 * tone(at, kTones[channel]);
                if (is_beep && channel == 0) level += 0.1 * tone(at, 3000);
                const int32_t sample = int32_t(level * 2147483647.0);
                uint8_t* target = &bytes_[(size_t(frame) * channels + channel) * width];
                if (width == 4) {
                    memcpy(target, &sample, 4);
                } else {
                    const int16_t reduced = int16_t(sample >> 16);
                    memcpy(target, &reduced, 2);
                }
            }
        }
    }

private:
    static double tone(int64_t at, int hz) { return std::sin(2 * M_PI * double(at * hz % kRate) / double(kRate)); }

    const int64_t first_, frames_, time_;
    std::vector<uint8_t> bytes_;
};

/// One sub-device. Lives until the process ends, like the plugin's own list.
class Device : public IDeckLink, public IDeckLinkInput, public IDeckLinkProfileAttributes, public IDeckLinkConfiguration, public IDeckLinkProfileManager {
public:
    explicit Device(int index) : index_(index), connector_(card().connectors[size_t(index)]) {}

    HRESULT QueryInterface(REFIID wanted, void** out) override {
        const auto is = [&](REFIID id) { return !memcmp(&wanted, &id, sizeof id); };
        *out = nullptr;
        if (is(IID_IDeckLinkInput)) *out = static_cast<IDeckLinkInput*>(this);
        if (is(IID_IDeckLinkProfileAttributes)) *out = static_cast<IDeckLinkProfileAttributes*>(this);
        if (is(IID_IDeckLinkConfiguration)) *out = static_cast<IDeckLinkConfiguration*>(this);
        if (is(IID_IDeckLinkProfileManager) && card().independent) *out = static_cast<IDeckLinkProfileManager*>(this);
        return *out ? S_OK : E_NOINTERFACE;
    }
    ULONG AddRef() override { return 1; }
    ULONG Release() override { return 1; }

    HRESULT GetModelName(const char** name) override { return *name = strdup(card().model), S_OK; }
    HRESULT GetDisplayName(const char** name) override {
        const bool has_number = card().connectors.size() > 1;
        return *name = strdup((card().model + (has_number ? " (" + std::to_string(index_ + 1) + ")" : "")).c_str()), S_OK;
    }

    HRESULT GetFlag(uint32_t id, bool* value) override {
        *value = id == BMDDeckLinkSupportsInputFormatDetection;
        return S_OK;
    }
    HRESULT GetInt(uint32_t id, int64_t* value) override {
        const char* order = getenv("FAKE_DECKLINK_IDS");
        const int place = order && !strcmp(order, "reversed") ? int(card().connectors.size()) - index_ : index_;
        if (id == BMDDeckLinkPersistentID) return *value = 0x5a000000 + place, S_OK;
        if (id == BMDDeckLinkMaximumAudioChannels) return *value = max_channels(), S_OK;
        return E_INVALIDARG;
    }
    HRESULT GetFloat(uint32_t, double*) override { return E_INVALIDARG; }
    HRESULT GetString(uint32_t, const char**) override { return E_INVALIDARG; }
    HRESULT SetFlag(BMDDeckLinkConfigurationID, bool) override { return S_OK; }
    HRESULT SetInt(BMDDeckLinkConfigurationID, int64_t) override { return S_OK; }
    HRESULT SetFloat(BMDDeckLinkConfigurationID, double) override { return S_OK; }
    HRESULT SetString(BMDDeckLinkConfigurationID, const char*) override { return S_OK; }
    HRESULT WriteConfigurationToPreferences() override { return S_OK; }

    HRESULT DoesSupportVideoMode(BMDVideoConnection, BMDDisplayMode id, BMDPixelFormat, BMDVideoInputConversionMode, BMDSupportedVideoModeFlags,
                                 BMDDisplayMode* actual, bool* supported) override {
        const Mode* mode = find_mode(id);
        *supported = mode && (card().uhd || !mode->is_uhd());
        if (actual) *actual = id;
        return S_OK;
    }
    HRESULT GetDisplayMode(BMDDisplayMode id, IDeckLinkDisplayMode** out) override {
        const Mode* mode = find_mode(id);
        *out = mode ? new DisplayMode(*mode) : nullptr;
        return mode ? S_OK : E_INVALIDARG;
    }
    HRESULT GetDisplayModeIterator(IDeckLinkDisplayModeIterator** out) override { return *out = new ModeIterator, S_OK; }
    HRESULT SetScreenPreviewCallback(IDeckLinkScreenPreviewCallback*) override { return E_NOTIMPL; }

    HRESULT EnableVideoInput(BMDDisplayMode id, BMDPixelFormat format, BMDVideoInputFlags flags) override {
        const Mode* mode = find_mode(id);
        if (!mode || (mode->is_uhd() && !card().uhd)) return E_INVALIDARG;
        if (!is_usable()) return E_ACCESSDENIED;
        std::lock_guard<std::mutex> hold(lock_);
        if (claim_ < 0) {
            claim_ = open(path("input" + std::to_string(connector_) + ".lock").c_str(), O_CREAT | O_RDWR | O_CLOEXEC, 0666);
            if (flock(claim_, LOCK_EX | LOCK_NB) != 0) {
                close(claim_);
                claim_ = -1;
                return E_ACCESSDENIED;
            }
        }
        mode_ = mode;
        format_ = format;
        detects_ = flags & bmdVideoInputEnableFormatDetection;
        return S_OK;
    }
    HRESULT DisableVideoInput() override {
        stop_and_wait();
        std::lock_guard<std::mutex> hold(lock_);
        if (claim_ >= 0) close(claim_);
        claim_ = -1;
        if (allocator_) allocator_->Decommit();
        return S_OK;
    }
    HRESULT GetAvailableVideoFrameCount(uint32_t* count) override { return *count = 0, S_OK; }
    HRESULT SetVideoInputFrameMemoryAllocator(IDeckLinkMemoryAllocator* allocator) override {
        std::lock_guard<std::mutex> hold(lock_);
        if (allocator) allocator->AddRef();
        if (allocator_) allocator_->Release();
        allocator_ = allocator;
        return S_OK;
    }
    HRESULT EnableAudioInput(BMDAudioSampleRate, BMDAudioSampleType type, uint32_t channels) override {
        if ((channels != 2 && channels != 8 && channels != 16) || int(channels) > max_channels()) return E_INVALIDARG;
        std::lock_guard<std::mutex> hold(lock_);
        sample_type_ = type;
        channels_ = channels;
        return S_OK;
    }
    HRESULT DisableAudioInput() override {
        std::lock_guard<std::mutex> hold(lock_);
        channels_ = 0;
        return S_OK;
    }
    HRESULT GetAvailableAudioSampleFrameCount(uint32_t* count) override { return *count = 0, S_OK; }
    HRESULT StartStreams() override {
        std::lock_guard<std::mutex> hold(lock_);
        if (claim_ < 0) return E_ACCESSDENIED;
        is_streaming_ = true;
        is_dead_ = false;
        stream_frame_ = 0;
        profile_at_start_ = read_file(profile_file());
        if (!is_worker_started_) std::thread([this] { run(); }).detach();
        is_worker_started_ = true;
        return S_OK;
    }
    HRESULT StopStreams() override { return stop_and_wait(), S_OK; }
    HRESULT PauseStreams() override {
        std::lock_guard<std::mutex> hold(lock_);
        is_streaming_ = !is_streaming_;
        return S_OK;
    }
    HRESULT FlushStreams() override { return S_OK; }
    HRESULT SetCallback(IDeckLinkInputCallback* callback) override {
        std::lock_guard<std::mutex> hold(lock_);
        callback_ = callback;
        return S_OK;
    }
    HRESULT GetHardwareReferenceClock(BMDTimeScale scale, BMDTimeValue* time, BMDTimeValue* in_frame, BMDTimeValue* per_frame) override {
        *time = int64_t(double(now_ns()) * double(scale) / kSecond);
        if (in_frame) *in_frame = 0;
        if (per_frame) *per_frame = 0;
        return S_OK;
    }

    HRESULT GetProfiles(IDeckLinkProfileIterator**) override { return E_NOTIMPL; }
    HRESULT GetProfile(BMDProfileID id, IDeckLinkProfile** out) override;
    HRESULT SetCallback(IDeckLinkProfileCallback*) override { return S_OK; }

    std::string profile_file() const { return "mode" + std::to_string((connector_ - 1) / card().group_size); }

private:
    /// Joined connectors leave only the first sub-device of the group alive.
    bool is_usable() const { return read_file(profile_file()) != "joined" || (connector_ - 1) % card().group_size == 0; }

    void stop_and_wait() {
        std::unique_lock<std::mutex> hold(lock_);
        is_streaming_ = false;
        if (std::this_thread::get_id() != worker_id_) idle_.wait(hold, [this] { return !is_calling_; });
    }

    void run() {
        worker_id_ = std::this_thread::get_id();
        const char* ppm = getenv("FAKE_DECKLINK_PPM");
        const double speed = 1 + (ppm ? atof(ppm) : 0) / 1e6;
        const Mode* running = nullptr;
        int64_t number = 0;
        while (true) {
            const Cable cable = read_cable(connector_);
            const Mode& mode = cable.mode ? *cable.mode : kModes[0];
            const double period = double(kSecond) * double(mode.den) / double(mode.num) / speed;
            if (running != &mode) {
                running = &mode;
                number = int64_t(double(now_ns()) / period);
            }
            number = std::max(number + 1, int64_t(double(now_ns()) / period) - 2);
            const int64_t captured_at = int64_t(double(number + 1) * period);
            std::this_thread::sleep_for(std::chrono::nanoseconds(captured_at + 1000000 - now_ns()));
            deliver(cable, mode, number, captured_at);
        }
    }

    void deliver(const Cable& cable, const Mode& signal, int64_t number, int64_t captured_at) {
        std::unique_lock<std::mutex> hold(lock_);
        // Changing the mode of a group stops the streams of all of it (SDK manual, 2.4.11).
        if (cable.state == "dead" || read_file(profile_file()) != profile_at_start_) is_dead_ = true;
        if (!is_streaming_ || is_dead_ || !callback_ || !allocator_) return;
        IDeckLinkInputCallback* callback = callback_;
        const bool has_signal = cable.state != "none" && cable.state != "dead";
        const BMDPixelFormat arriving = cable.ten_bit ? bmdFormat10BitYUV : bmdFormat8BitYUV;
        is_calling_ = true;
        if (has_signal && detects_ && (mode_ != &signal || format_ != arriving)) {
            hold.unlock();
            auto* display = new DisplayMode(signal);
            callback->VideoInputFormatChanged(bmdVideoInputDisplayModeChanged, display,
                                              bmdDetectedVideoInputYCbCr422 | (cable.ten_bit ? bmdDetectedVideoInput10BitDepth : bmdDetectedVideoInput8BitDepth));
            display->Release();
            hold.lock();
        } else {
            const int64_t stream_frame = stream_frame_++;
            const uint32_t channels = channels_;
            const BMDAudioSampleType type = sample_type_;
            auto* frame = new Frame(*mode_, format_, allocator_);
            hold.unlock();
            frame->has_signal = has_signal && mode_ == &signal;
            frame->stream_frame = stream_frame;
            frame->captured_at = captured_at;
            const auto first_sample = [&](int64_t n) { return n * kRate * signal.den / signal.num; };
            const auto flash_of = [&](int64_t second) { return (second * signal.num + signal.den - 1) / signal.den; };
            const int64_t second = number * signal.den / signal.num;
            const bool is_flash = flash_of(second) == number || flash_of(second + 1) == number;
            frame->paint(connector_, number, frame->has_signal && is_flash);
            Packet* packet = nullptr;
            if (channels && cable.state != "mute") {
                packet = new Packet(first_sample(number), first_sample(number + 1) - first_sample(number), first_sample(stream_frame));
                packet->fill(type, channels, frame->has_signal,
                             {first_sample(flash_of(second - 1)), first_sample(flash_of(second)), first_sample(flash_of(second + 1))});
            }
            callback->VideoInputFrameArrived(frame, packet);
            frame->Release();
            if (packet) packet->Release();
            hold.lock();
        }
        is_calling_ = false;
        idle_.notify_all();
    }

    const int index_, connector_;
    std::mutex lock_;
    std::condition_variable idle_;
    std::atomic<std::thread::id> worker_id_;
    bool is_worker_started_ = false, is_streaming_ = false, is_calling_ = false, is_dead_ = false, detects_ = false;
    int claim_ = -1;
    const Mode* mode_ = &kModes[0];
    BMDPixelFormat format_ = bmdFormat8BitYUV;
    BMDAudioSampleType sample_type_ = bmdAudioSampleType32bitInteger;
    uint32_t channels_ = 0;
    int64_t stream_frame_ = 0;
    std::string profile_at_start_;
    IDeckLinkMemoryAllocator* allocator_ = nullptr;
    IDeckLinkInputCallback* callback_ = nullptr;
};

class Profile : public Counted<IDeckLinkProfile> {
public:
    explicit Profile(Device* device) : device_(device) {}
    HRESULT GetDevice(IDeckLink** out) override { return *out = device_, S_OK; }
    HRESULT IsActive(bool* active) override { return *active = read_file(device_->profile_file()) != "joined", S_OK; }
    HRESULT SetActive() override {
        // An already active mode disturbs nothing.
        if (read_file(device_->profile_file()) == "joined") std::ofstream(path(device_->profile_file())) << "independent\n";
        return S_OK;
    }
    HRESULT GetPeers(IDeckLinkProfileIterator**) override { return E_NOTIMPL; }

private:
    Device* device_;
};

HRESULT Device::GetProfile(BMDProfileID id, IDeckLinkProfile** out) {
    *out = id == card().independent ? new Profile(this) : nullptr;
    return *out ? S_OK : E_INVALIDARG;
}

std::vector<Device*>& devices() {
    static auto* all = [] {
        auto* list = new std::vector<Device*>;
        for (size_t index = 0; index < card().connectors.size(); index++) list->push_back(new Device(int(index)));
        return list;
    }();
    return *all;
}

class Iterator : public Counted<IDeckLinkIterator> {
public:
    HRESULT Next(IDeckLink** out) override {
        if (next_ == devices().size()) return *out = nullptr, S_FALSE;
        return *out = devices()[next_++], S_OK;
    }

private:
    size_t next_ = 0;
};

}  // namespace

extern "C" {
IDeckLinkIterator* CreateDeckLinkIteratorInstance_0004() { return new Iterator; }
IDeckLinkAPIInformation* CreateDeckLinkAPIInformationInstance_0001() { return nullptr; }
IDeckLinkVideoConversion* CreateVideoConversionInstance_0001() { return nullptr; }
IDeckLinkDiscovery* CreateDeckLinkDiscoveryInstance_0003() { return nullptr; }
IDeckLinkVideoFrameAncillaryPackets* CreateVideoFrameAncillaryPacketsInstance_0001() { return nullptr; }
}
