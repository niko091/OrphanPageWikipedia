// Local worker for the pinned upstream fastText 0.9.3 engine. Rust communicates
// through bounded request batches; no foreign pointers cross the boundary.
#include "fasttext.h"
#include <algorithm>
#include <array>
#include <cstdint>
#include <exception>
#include <cstring>
#include <future>
#include <unordered_map>
#include <iostream>
#include <limits>
#include <sstream>
#include <string>
#include <vector>

namespace {
void write_u32(std::uint32_t value) {
  std::array<char, 4> bytes{};
  for (unsigned i = 0; i < bytes.size(); ++i)
    bytes[i] = static_cast<char>((value >> (8 * i)) & 255);
  std::cout.write(bytes.data(), bytes.size());
}
std::uint32_t read_u32() {
  std::array<unsigned char, 4> bytes{};
  for (auto &byte : bytes) {
    const auto next = std::cin.get();
    if (next == std::char_traits<char>::eof())
      throw std::runtime_error("Incomplete fastText request");
    byte = static_cast<unsigned char>(next);
  }
  std::uint32_t value = 0;
  for (unsigned i = 0; i < bytes.size(); ++i)
    value |= std::uint32_t(bytes[i]) << (8 * i);
  return value;
}
void write_string(const std::string &value) {
  const auto size = std::uint64_t(value.size());
  write_u32(static_cast<std::uint32_t>(size));
  write_u32(static_cast<std::uint32_t>(size >> 32));
  std::cout.write(value.data(), static_cast<std::streamsize>(value.size()));
}
std::string read_string() {
  const auto low = read_u32();
  const auto high = read_u32();
  const auto size = std::uint64_t(low) | (std::uint64_t(high) << 32);
  if (size > std::uint64_t(std::numeric_limits<std::streamsize>::max()))
    throw std::runtime_error("fastText request is too large for this platform");
  std::string value(static_cast<std::size_t>(size), '\0');
  std::cin.read(value.data(), static_cast<std::streamsize>(value.size()));
  if (!std::cin || value.find('\0') != std::string::npos ||
      value.find('\n') != std::string::npos)
    throw std::runtime_error("Invalid fastText input line");
  return value;
}
std::vector<std::string> read_batch(std::uint32_t maximum) {
  const auto count = read_u32();
  if (count > maximum)
    throw std::runtime_error("Invalid fastText batch size");
  std::vector<std::string> inputs;
  inputs.reserve(count);
  for (std::uint32_t i = 0; i < count; ++i)
    inputs.push_back(read_string());
  return inputs;
}
}

int main(int argc, char **argv) {
  std::ios::sync_with_stdio(false);
  std::cin.tie(nullptr);
  try {
    if (argc != 3)
      throw std::runtime_error("Expected one verified model path");
    const auto workers = std::clamp(std::stoi(argv[2]), 1, 32);
    fasttext::FastText model;
    model.loadModel(argv[1]);
    if (model.getArgs().model != fasttext::model_name::sup)
      throw std::runtime_error("Expected a supervised fastText model");
    const auto dictionary = model.getDictionary();
    if (dictionary->nlabels() != 64)
      throw std::runtime_error("Expected all 64 approved topic labels");
    write_u32(0);
    write_u32(static_cast<std::uint32_t>(dictionary->nlabels()));
    std::unordered_map<std::string, std::uint32_t> label_ids;
    for (std::int32_t i = 0; i < dictionary->nlabels(); ++i) {
      const auto label = dictionary->getLabel(i);
      label_ids.emplace(label, i);
      write_string(label);
    }
    std::cout.flush();
    while (true) {
      const auto operation = std::cin.get();
      if (operation == std::char_traits<char>::eof())
        return 0;
      if (operation == 1) {
        const auto words = read_batch(4096);
        write_u32(0);
        write_u32(static_cast<std::uint32_t>(words.size()));
        for (const auto &word : words)
          write_u32(static_cast<std::uint32_t>(model.getWordId(word)));
      } else if (operation == 2) {
        const auto inputs = read_batch(10000);
        write_u32(0);
        write_u32(static_cast<std::uint32_t>(inputs.size()));
        // A shared read-only model, with independent prediction state per line.
        // Return results in request order regardless of worker completion order.
        using Scores = std::vector<std::pair<fasttext::real, std::string>>;
        std::vector<Scores> results(inputs.size());
        const auto count = std::min<std::size_t>(workers, 1 + inputs.size() / 128);
        const auto predict = [&](std::size_t offset) {
          for (auto i = offset; i < inputs.size(); i += count) {
            std::istringstream stream(inputs[i] + "\n");
            model.predictLine(stream, results[i], -1, 0.0);
          }
        };
        std::vector<std::future<void>> tasks;
        for (std::size_t i = 1; i < count; ++i)
          tasks.push_back(std::async(std::launch::async, predict, i));
        predict(0);
        for (auto &task : tasks)
          task.get();
        for (const auto &predictions : results) {
          if (predictions.size() > 64)
            throw std::runtime_error("Unexpected fastText prediction size");
          write_u32(0);
          write_u32(static_cast<std::uint32_t>(predictions.size()));
          for (const auto &prediction : predictions) {
            write_u32(label_ids.at(prediction.second));
            std::uint32_t bits;
            static_assert(sizeof(bits) == sizeof(prediction.first));
            std::memcpy(&bits, &prediction.first, sizeof(bits));
            write_u32(bits);
          }
        }
      } else {
        throw std::runtime_error("Unknown fastText operation");
      }
      std::cout.flush();
      if (!std::cout)
        return 1;
    }
  } catch (const std::exception &error) {
    write_u32(1);
    write_string(error.what());
    std::cout.flush();
    return 1;
  }
}
