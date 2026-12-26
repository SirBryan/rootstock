// Prints what LLVM makes of A64 instruction words, for `against-llvm` to compare the decoder with.
//
// C++, since LLVM offers its text without aliases through its C++ interface only. `against-llvm` compiles it.
//     llvm-words FIRST LAST        the words FIRST to LAST, one line each
//     llvm-words < WORDS           words from standard input, in hexadecimal
//
// A line is LLVM's text without its aliases, or empty where LLVM has no instruction, with "?" first where it calls the
// encoding unpredictable.
#include "llvm/MC/MCAsmInfo.h"
#include "llvm/MC/MCContext.h"
#include "llvm/MC/MCDisassembler/MCDisassembler.h"
#include "llvm/MC/MCInst.h"
#include "llvm/MC/MCInstPrinter.h"
#include "llvm/MC/MCInstrInfo.h"
#include "llvm/MC/MCRegisterInfo.h"
#include "llvm/MC/MCSubtargetInfo.h"
#include "llvm/MC/MCTargetOptions.h"
#include "llvm/MC/TargetRegistry.h"
#include "llvm/Support/TargetSelect.h"
#include "llvm/Support/raw_ostream.h"
#include "llvm/TargetParser/Triple.h"
#include <cinttypes>
#include <cstdio>
#include <cstdlib>
#include <memory>

using namespace llvm;

int main(int argc, char **argv) {
  LLVMInitializeAArch64TargetInfo();
  LLVMInitializeAArch64TargetMC();
  LLVMInitializeAArch64Disassembler();
  Triple triple("aarch64-linux-gnu");
  std::string error;
  const Target *target = TargetRegistry::lookupTarget(triple, error);
  if (!target) {
    errs() << error << "\n";
    return 1;
  }
  MCTargetOptions options;
  std::unique_ptr<MCRegisterInfo> registers(target->createMCRegInfo(triple));
  std::unique_ptr<MCAsmInfo> info(target->createMCAsmInfo(*registers, triple, options));
  std::unique_ptr<MCSubtargetInfo> subtarget(target->createMCSubtargetInfo(triple, "", "+all"));
  std::unique_ptr<MCInstrInfo> instructions(target->createMCInstrInfo());
  MCContext context(triple, *info, *registers, *subtarget);
  std::unique_ptr<MCDisassembler> disassembler(target->createMCDisassembler(*subtarget, context));
  std::unique_ptr<MCInstPrinter> printer(target->createMCInstPrinter(triple, 0, *info, *instructions, *registers));
  printer->applyTargetSpecificCLOption("no-aliases");
  // Without aliases an unshifted index is printed as a shifted one, so those have a printer with them.
  std::unique_ptr<MCInstPrinter> indexed(target->createMCInstPrinter(triple, 0, *info, *instructions, *registers));
  printer->setPrintImmHex(false);

  outs().SetBufferSize(1 << 20);
  auto bitfield = [&](const char *name, const MCInst &inst, unsigned source) {
    outs() << name;
    printer->printRegName(outs(), inst.getOperand(0).getReg());
    outs() << ", ";
    printer->printRegName(outs(), inst.getOperand(source).getReg());
    outs() << ", #" << inst.getOperand(source + 1).getImm() << ", #" << inst.getOperand(source + 2).getImm();
  };
  auto print = [&](uint32_t word) {
    uint8_t bytes[4] = {uint8_t(word), uint8_t(word >> 8), uint8_t(word >> 16), uint8_t(word >> 24)};
    MCInst inst;
    uint64_t size;
    auto status = disassembler->getInstruction(inst, size, bytes, 0, nulls());
    if (status == MCDisassembler::SoftFail)
      outs() << '?';
    if (status != MCDisassembler::Fail) {
      // The bitfield moves keep their aliases whatever is asked for.
      StringRef name = instructions->getName(inst.getOpcode());
      if (name.consume_front("SBFM") || name.consume_front("UBFM")) {
        bitfield((word >> 29 & 3) == 0 ? "sbfm " : "ubfm ", inst, 1);
      } else if (name == "BFMWri" || name == "BFMXri") {
        // Its second operand is the destination again.
        bitfield("bfm ", inst, 2);
      } else {
        auto &with = name.ends_with("roX") || name.ends_with("roW") ? indexed : printer;
        with->printInst(&inst, 0, "", *subtarget, outs());
      }
    }
    outs() << '\n';
  };
  if (argc == 3) {
    uint64_t last = strtoull(argv[2], nullptr, 0);
    for (uint64_t word = strtoull(argv[1], nullptr, 0); word <= last; word++)
      print(uint32_t(word));
  } else {
    uint32_t word;
    while (scanf("%" SCNx32, &word) == 1)
      print(word);
  }
  return 0;
}
