#!/usr/bin/env python3
"""A harness-owned PCM producer, shared by both Pulse protocol backends."""
import math
import os
import signal
import struct
import stat
import sys
import subprocess
import time


class ToneFeeders:
    """Owned writers for pipe-source modules; shutdown always reaps them."""

    def __init__(self, directory, specification):
        self.directory = directory
        self.specification = specification
        self.children = []

    def start(self):
        try:
            for name, frequency in self.specification:
                path = self.directory / name
                self.children.append(subprocess.Popen(
                    ['/usr/bin/python3', __file__, str(path), str(frequency)],
                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL))
        except BaseException:
            self.stop()
            raise

    def stop(self):
        for child in self.children:
            if child.poll() is None:
                child.terminate()
        for child in self.children:
            try:
                child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
        self.children.clear()


def pcm(frequency, frames=4800, rate=48000):
    # All fixture frequencies have an integral number of cycles in 100 ms.
    return b''.join(struct.pack('<hh', sample, sample) for sample in
                   (int(16384 * math.sin(2 * math.pi * frequency * frame / rate))
                    for frame in range(frames)))


def sample_period(delay):
    # sleep: exempt this is the synthetic audio device's sample clock, never a readiness wait
    time.sleep(delay)


def clocked_pcm(descriptor, frequency, *, now=time.monotonic, wait=sample_period, write=os.write):
    # PulseAudio's pipe source reads ahead of its sink so FIFO backpressure isn't a clock;
    # precompute 100 ms periods with one-period lookahead, and resume delayed deadlines from now
    # instead of flooding a catch-up queue.
    data = pcm(frequency)
    packet = len(data)
    period = packet / (48000 * 4)
    deadline = now() - period
    while True:
        if now() > deadline + period:
            deadline = now()
        deadline += period
        remaining = memoryview(data)
        while remaining:
            try:
                count = write(descriptor, remaining)
            except InterruptedError:
                continue
            if count <= 0:
                raise OSError('private PCM writer made no progress')
            remaining = remaining[count:]
        delay = deadline - now()
        if delay > 0:
            wait(delay)


def feed(path, frequency):
    # The owner starts writers after loading and observing its pipe-source
    # modules. The native server has created each FIFO before admitting it.
    if not stat.S_ISFIFO(os.stat(path).st_mode):
        raise ValueError('private tone target is not a FIFO')
    descriptor = os.open(path, os.O_WRONLY)
    try:
        clocked_pcm(descriptor, frequency)
    finally:
        os.close(descriptor)


if __name__ == '__main__':
    signal.signal(signal.SIGPIPE, signal.SIG_DFL)
    feed(sys.argv[1], float(sys.argv[2]))
