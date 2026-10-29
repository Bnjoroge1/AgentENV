#include <fcntl.h>
#include <linux/kvm.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <unistd.h>

int main(void) {
    int kvm = open("/dev/kvm", O_RDWR);
    if (kvm < 0) { perror("open /dev/kvm"); return 1; }
    int version = ioctl(kvm, KVM_GET_API_VERSION, 0);
    if (version != KVM_API_VERSION) {
        fprintf(stderr, "KVM_GET_API_VERSION=%d expected=%d\n", version, KVM_API_VERSION);
        close(kvm);
        return 1;
    }
    int vm = ioctl(kvm, KVM_CREATE_VM, 0);
    if (vm < 0) { perror("KVM_CREATE_VM"); close(kvm); return 1; }
    int vcpu = ioctl(vm, KVM_CREATE_VCPU, 0);
    if (vcpu < 0) { perror("KVM_CREATE_VCPU"); close(vm); close(kvm); return 1; }
    puts("nested KVM_GET_API_VERSION/KVM_CREATE_VM/KVM_CREATE_VCPU: PASS");
    close(vcpu);
    close(vm);
    close(kvm);
    return 0;
}
