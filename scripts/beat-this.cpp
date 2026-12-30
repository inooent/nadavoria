// Windows CPU worker. Read two 12-second mono clips and return 50 beat/downbeat pairs per second.
#define NOMINMAX
#define ORT_API_MANUAL_INIT
#include <windows.h>
#include <fcntl.h>
#include <io.h>
#include <cmath>
#include <cstdio>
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
        return 0;
    }
    opts.SetGraphOptimizationLevel(GraphOptimizationLevel::ORT_DISABLE_ALL);
    opts.AddConfigEntry("session.use_ort_model_bytes_directly", "1");
    opts.AddConfigEntry("session.use_ort_model_bytes_for_initializers", "1");
    opts.AddConfigEntry("session.disable_prepacking", "1");
    auto cpu = Ort::MemoryInfo::CreateCpu(OrtArenaAllocator, OrtMemTypeDefault);
    const char *audio = "audio", *mel = "mel";
    Floats features[2];
    {
        Model frontWeights(L"logmel.ort");
        Ort::Session front(env, frontWeights.data, frontWeights.size, opts);
        std::vector<short> pcm(samples);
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
    // Four seconds retain the beat pattern while bounding the attention buffers.
    constexpr int chunk = 200;
    static_assert(frames % chunk == 0);
    const int64_t shape[] = {1, chunk, 128};
    for (auto &f : features) {
        for (int base = 0; base < frames; base += chunk) {
            auto x = Ort::Value::CreateTensor<float>(cpu, f.data() + base * 128, chunk * 128, shape, 3);
            auto y = net.Run(Ort::RunOptions{nullptr}, &mel, &x, 1, outputs, 2);
            unsigned char result[chunk][2];
            for (int ch = 0; ch < 2; ch++) {
                if (y[ch].GetTensorTypeAndShapeInfo().GetElementCount() != chunk)
                    return 4;
                auto scores = y[ch].GetTensorData<float>();
                for (int i = 0; i < chunk; i++) {
                    if (!std::isfinite(scores[i]))
                        return 4;
                    result[i][ch] = static_cast<unsigned char>(255.f / (1.f + std::exp(-scores[i])) + .5f);
                }
            }
            if (fwrite(result, 1, sizeof(result), stdout) != sizeof(result))
                return 5;
        }
    }
    return 0;
} catch (const std::exception &e) {
    fprintf(stderr, "%s\n", e.what());
    return 1;
}
