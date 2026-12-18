// SPDX-License-Identifier: GPL-2.0
/*
 * x64hv: x64_hypervisor の hypercall を Linux から呼ぶ kernel module
 *
 * HV を CPUID で検出し、hypercall の結果を sysfs（/sys/kernel/x64hv/）で見せる。
 * ABI は docs/hypercall.md を正とし、値は support/hvabi と一致させる。
 */
#include <linux/kobject.h>
#include <linux/module.h>
#include <linux/string.h>
#include <linux/sysfs.h>
#include <asm/cpufeature.h>
#include <asm/processor.h>

#define X64HV_CPUID_BASE 0x40000000
#define X64HV_SIGNATURE "x64-hv-thin\0"

/* hypercall 番号 */
#define HV_GET_VERSION 0x0000
#define HV_GET_FEATURES 0x0001

/* RAX = 番号、戻り値は RAX（負ならエラー）。引数を取る hypercall はまだない */
static long x64hv_call0(unsigned long nr)
{
	long ret;

	asm volatile("vmcall" : "=a"(ret) : "a"(nr) : "memory");
	return ret;
}

static bool x64hv_detect(void)
{
	unsigned int eax, signature[3];

	if (!boot_cpu_has(X86_FEATURE_HYPERVISOR))
		return false;
	cpuid(X64HV_CPUID_BASE, &eax, &signature[0], &signature[1], &signature[2]);
	return memcmp(signature, X64HV_SIGNATURE, sizeof(signature)) == 0;
}

static ssize_t version_show(struct kobject *kobj, struct kobj_attribute *attr, char *buf)
{
	long version = x64hv_call0(HV_GET_VERSION);

	if (version < 0)
		return sysfs_emit(buf, "error %ld\n", version);
	return sysfs_emit(buf, "%ld.%ld\n", version >> 16, version & 0xffff);
}

static ssize_t features_show(struct kobject *kobj, struct kobj_attribute *attr, char *buf)
{
	long features = x64hv_call0(HV_GET_FEATURES);

	if (features < 0)
		return sysfs_emit(buf, "error %ld\n", features);
	return sysfs_emit(buf, "%#lx\n", features);
}

static struct kobj_attribute version_attr = __ATTR_RO(version);
static struct kobj_attribute features_attr = __ATTR_RO(features);

static struct attribute *x64hv_attrs[] = {
	&version_attr.attr,
	&features_attr.attr,
	NULL,
};

static const struct attribute_group x64hv_group = {
	.attrs = x64hv_attrs,
};

static struct kobject *x64hv_kobj;

static int __init x64hv_init(void)
{
	int ret;

	if (!x64hv_detect()) {
		pr_info("x64hv: hypervisor not found\n");
		return -ENODEV;
	}
	x64hv_kobj = kobject_create_and_add("x64hv", kernel_kobj);
	if (!x64hv_kobj)
		return -ENOMEM;
	ret = sysfs_create_group(x64hv_kobj, &x64hv_group);
	if (ret) {
		kobject_put(x64hv_kobj);
		return ret;
	}
	pr_info("x64hv: hypervisor found\n");
	return 0;
}

static void __exit x64hv_exit(void)
{
	kobject_put(x64hv_kobj);
}

module_init(x64hv_init);
module_exit(x64hv_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("x64_hypervisor hypercall interface");
