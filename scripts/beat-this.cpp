// Windows CPU worker, asked with two numbers: of how many 12-second mono clips to tell the voice, and of how many after
// them the beat. Of each it returns whether somebody sings, once every 512 samples, or 50 beat/downbeat pairs a second.
#define NOMINMAX
#define ORT_API_MANUAL_INIT
#include <windows.h>
#include <fcntl.h>
#include <io.h>
#include <algorithm>
#include <cmath>
#include <complex>
#include <cstdio>
#include <cstdlib>
#include <vector>
#include "onnxruntime_cxx_api.h"

constexpr int frames = 600;
constexpr int samples = frames * 441;
using Floats = std::vector<float>;

struct Model {
    HANDLE file, mapping;
    const void *data;
    size_t size;
    explicit Model(const wchar_t *path) {
        file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING, 0, nullptr);
        if (file == INVALID_HANDLE_VALUE)
            throw std::runtime_error("missing model");
        size = GetFileSize(file, nullptr);
        mapping = CreateFileMappingW(file, nullptr, PAGE_READONLY, 0, 0, nullptr);
        data = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        if (!data)
            throw std::runtime_error("cannot map model");
    }
    ~Model() {
        UnmapViewOfFile(data);
        CloseHandle(mapping);
        CloseHandle(file);
    }
};

// The voice model wants 512 spectra of 1024 bins, each bin 10.8 Hz wide.
constexpr int spectra = 512, bins = 1024, size = 2048, hop = 512;

void fft(std::vector<std::complex<float>> &a) {
    const size_t n = a.size();
    for (size_t i = 1, j = 0; i < n; i++) {
        size_t bit = n >> 1;
        for (; j & bit; bit >>= 1)
            j ^= bit;
        j ^= bit;
        if (i < j)
            std::swap(a[i], a[j]);
    }
    for (size_t len = 2; len <= n; len *= 2)
        for (size_t k = 0; k < len / 2; k++) {
            const auto turn = std::polar(1.f, -6.2831853f * k / len);
            for (size_t i = k; i < n; i += len) {
                const auto odd = a[i + len / 2] * turn;
                a[i + len / 2] = a[i] - odd;
                a[i] += odd;
            }
        }
}

Floats spectrum(const std::vector<short> &pcm) {
    Floats all(2 * spectra * bins);
    std::vector<std::complex<float>> a(size);
    for (int f = 0; f < spectra; f++) {
        for (int i = 0; i < size; i++) {
            const int at = f * hop - (size - hop) / 2 + i;
            const float x = at < 0 || at >= samples ? 0.f : pcm[at] / 32768.f;
            // Twice as loud as it is: the model was made for windows of twice as many samples.
            a[i] = x * (1.f - std::cos(6.2831853f * i / size));
        }
        fft(a);
        for (int k = 0; k < bins; k++)
            all[f * bins + k] = std::abs(a[k]);
    }
    // Both channels.
    std::copy_n(all.begin(), spectra * bins, all.begin() + spectra * bins);
    return all;
}

int main(int argc, char **argv) try {
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    auto dll = LoadLibraryExW(L"onnxruntime.dll", nullptr,
                              LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!dll)
        return 2;
    auto get = reinterpret_cast<decltype(&OrtGetApiBase)>(GetProcAddress(dll, "OrtGetApiBase"));
    if (!get || !get()->GetApi(ORT_API_VERSION))
        return 2;
    Ort::InitApi(get()->GetApi(ORT_API_VERSION));
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
    Ort::Env env(ORT_LOGGING_LEVEL_ERROR, "beats");
    Ort::SessionOptions opts;
    opts.SetIntraOpNumThreads(1).SetInterOpNumThreads(1).DisableCpuMemArena().DisableMemPattern();
    if (argc == 2 && std::string(argv[1]) == "--prepare") {
        opts.SetGraphOptimizationLevel(GraphOptimizationLevel::ORT_ENABLE_BASIC);
        opts.SetOptimizedModelFilePath(L"logmel.ort");
        {
            Ort::Session prepare(env, L"logmel.onnx", opts);
        }
        opts.SetOptimizedModelFilePath(L"beat_this_small0.ort");
        {
            Ort::Session prepare(env, L"beat_this_small0.onnx", opts);
        }
        opts.SetOptimizedModelFilePath(L"vocals.ort");
        {
            Ort::Session prepare(env, L"vocals.onnx", opts);
        }
        return 0;
    }
    opts.SetGraphOptimizationLevel(GraphOptimizationLevel::ORT_DISABLE_ALL);
    opts.AddConfigEntry("session.use_ort_model_bytes_directly", "1");
    opts.AddConfigEntry("session.use_ort_model_bytes_for_initializers", "1");
    opts.AddConfigEntry("session.disable_prepacking", "1");
    if (argc != 3)
        return 6;
    const int voices = std::atoi(argv[1]), beats = std::atoi(argv[2]);
    if (voices < 0 || voices > 4 || beats < 0 || beats > 4)
        return 6;
    auto cpu = Ort::MemoryInfo::CreateCpu(OrtArenaAllocator, OrtMemTypeDefault);
    std::vector<short> pcm(samples);
    if (voices) {
        Model weights(L"vocals.ort");
        Ort::Session net(env, weights.data, weights.size, opts);
        const char *in = "x", *out = "y";
        const int64_t shape[] = {2, 1, spectra, bins};
        for (int clip = 0; clip < voices; clip++) {
            if (fread(pcm.data(), sizeof(short), samples, stdin) != samples)
                return 3;
            auto all = spectrum(pcm);
            auto x = Ort::Value::CreateTensor<float>(cpu, all.data(), all.size(), shape, 4);
            auto y = net.Run(Ort::RunOptions{nullptr}, &in, &x, 1, &out, 1);
            if (y[0].GetTensorTypeAndShapeInfo().GetElementCount() != all.size())
                return 4;
            auto voice = y[0].GetTensorData<float>();
            Floats sung(spectra), loud(spectra);
            for (int f = 0; f < spectra; f++)
                for (int k = f * bins; k < (f + 1) * bins; k++) {
                    sung[f] += voice[k] * voice[k];
                    loud[f] += all[k] * all[k];
                }
            std::nth_element(loud.begin(), loud.begin() + spectra * 3 / 4, loud.end());
            // Half a second of voice, against how loud the clip usually is.
            const float least = std::max(loud[spectra * 3 / 4] * 0.025f, 1e-6f);
            unsigned char result[spectra];
            for (int f = 0; f < spectra; f++) {
                const int from = std::max(f - 11, 0), to = std::min(f + 11, spectra);
                float sum = 0;
                for (int i = from; i < to; i++)
                    sum += sung[i];
                result[f] = sum / (to - from) > least;
            }
            if (fwrite(result, 1, sizeof(result), stdout) != sizeof(result))
                return 5;
        }
    }
    if (!beats)
        return 0;
    const char *audio = "audio", *mel = "mel";
    std::vector<Floats> features(beats);
    {
        Model frontWeights(L"logmel.ort");
        Ort::Session front(env, frontWeights.data, frontWeights.size, opts);
        Floats mono(samples);
        const int64_t shape[] = {1, samples};
        for (auto &f : features) {
            if (fread(pcm.data(), sizeof(short), samples, stdin) != samples)
                return 3;
            for (int i = 0; i < samples; i++)
                mono[i] = pcm[i] / 32768.f;
            auto x = Ort::Value::CreateTensor<float>(cpu, mono.data(), samples, shape, 2);
            auto result = front.Run(Ort::RunOptions{nullptr}, &audio, &x, 1, &mel, 1);
            if (result[0].GetTensorTypeAndShapeInfo().GetElementCount() < frames * 128)
                return 4;
            auto data = result[0].GetTensorData<float>();
            f.assign(data, data + frames * 128);
        }
    }
    Model weights(L"beat_this_small0.ort");
    Ort::Session net(env, weights.data, weights.size, opts);
    const char *outputs[] = {"beat_logits", "downbeat_logits"};
    // In one piece: with less around it the model loses the beat more often.
    const int64_t shape[] = {1, frames, 128};
    for (auto &f : features) {
        auto x = Ort::Value::CreateTensor<float>(cpu, f.data(), f.size(), shape, 3);
        auto y = net.Run(Ort::RunOptions{nullptr}, &mel, &x, 1, outputs, 2);
        unsigned char result[frames][2];
        for (int ch = 0; ch < 2; ch++) {
            if (y[ch].GetTensorTypeAndShapeInfo().GetElementCount() != frames)
                return 4;
            auto scores = y[ch].GetTensorData<float>();
            for (int i = 0; i < frames; i++) {
                if (!std::isfinite(scores[i]))
                    return 4;
                result[i][ch] = static_cast<unsigned char>(255.f / (1.f + std::exp(-scores[i])) + .5f);
            }
        }
        if (fwrite(result, 1, sizeof(result), stdout) != sizeof(result))
            return 5;
    }
    return 0;
} catch (const std::exception &e) {
    fprintf(stderr, "%s\n", e.what());
    return 1;
}
