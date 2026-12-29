#!/bin/bash
# The first process of the guest: mounts, runs the job of the shared folder, ends the machine.
export PATH=/usr/sbin:/usr/bin:/sbin:/bin HOME=/root
mount -t proc proc /proc; mount -t sysfs sys /sys; mount -t devtmpfs dev /dev 2>/dev/null
for d in /dev/shm /tmp /run; do mkdir -p "$d"; mount -t tmpfs tmpfs "$d"; done
mount -t 9p -o trans=virtio,version=9p2000.L share /share
python3 -c 'import fcntl, socket, struct
fcntl.ioctl(socket.socket(), 0x8914, struct.pack("16sh14x", b"lo", 0x1 | 0x40))'   # loopback up
bash /share/job.sh > /share/job.out 2>&1; echo "exit $?" >> /share/job.out
echo o > /proc/sysrq-trigger; sleep 60
