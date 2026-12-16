// RM が OS に求める関数のうち、aios と机の PC の GeForce には要らないもの (サーバー、ARM の組みこみ、ノート PC、CUDA だけの
// もの)。型は見ない (引数は読まず、答えは rax だけ) ので、NVIDIA のヘッダーは入れない。新しい版で増えたものは、build.sh が
// 「決まっていない名前」として出す
//   NO     ない、しない (0)。ふつうに呼ばれるもの
//   MINUS  ない (-1)
//   NOSUP  NV_ERR_NOT_SUPPORTED (0x56)
//   LOUD   呼ばれないはずのもの: 0 を返し、名前を 1 度だけ出す
#include "aios.h"

#define NO(f) long f(void) { return 0; }
#define MINUS(f) long f(void) { return -1; }
#define NOSUP(f) long f(void) { return 0x56; }
#define LOUD(f) long f(void) { ABSENT(); return 0; }

// ---- 機密計算 (サーバーの GPU だけ) ----

NO(os_is_tdisp_tdi_run_state)
NOSUP(os_read_device_cert_digests) NOSUP(os_read_device_certificate)
LOUD(libspdm_aead_aes_gcm_decrypt) LOUD(libspdm_aead_aes_gcm_decrypt_prealloc) LOUD(libspdm_aead_aes_gcm_encrypt)
LOUD(libspdm_aead_aes_gcm_encrypt_prealloc) LOUD(libspdm_aead_free) LOUD(libspdm_aead_gcm_prealloc)
LOUD(libspdm_asn1_get_tag) LOUD(libspdm_check_crypto_backend) LOUD(libspdm_decode_base64) LOUD(libspdm_ec_compute_key)
LOUD(libspdm_ec_free) LOUD(libspdm_ec_generate_key) LOUD(libspdm_ec_get_public_key_from_x509)
LOUD(libspdm_ec_new_by_nid) LOUD(libspdm_ecdsa_sign) LOUD(libspdm_ecdsa_verify) LOUD(libspdm_encode_base64)
LOUD(libspdm_hkdf_sha256_expand) LOUD(libspdm_hkdf_sha256_extract) LOUD(libspdm_hkdf_sha384_expand)
LOUD(libspdm_hkdf_sha384_extract) LOUD(libspdm_hmac_sha256_all) LOUD(libspdm_hmac_sha256_final)
LOUD(libspdm_hmac_sha256_free) LOUD(libspdm_hmac_sha256_new) LOUD(libspdm_hmac_sha256_set_key)
LOUD(libspdm_hmac_sha256_update) LOUD(libspdm_hmac_sha384_all) LOUD(libspdm_random_bytes) LOUD(libspdm_rsa_free)
LOUD(libspdm_rsa_get_public_key_from_x509) LOUD(libspdm_rsa_new) LOUD(libspdm_rsa_pss_sign)
LOUD(libspdm_rsa_pss_verify) LOUD(libspdm_rsa_set_key) LOUD(libspdm_sha256_duplicate) LOUD(libspdm_sha256_final)
LOUD(libspdm_sha256_free) LOUD(libspdm_sha256_hash_all) LOUD(libspdm_sha256_init) LOUD(libspdm_sha256_new)
LOUD(libspdm_sha256_update) LOUD(libspdm_sha384_duplicate) LOUD(libspdm_sha384_final) LOUD(libspdm_sha384_free)
LOUD(libspdm_sha384_hash_all) LOUD(libspdm_sha384_init) LOUD(libspdm_sha384_new) LOUD(libspdm_sha384_update)
LOUD(libspdm_x509_compare_date_time) LOUD(libspdm_x509_get_cert_from_cert_chain)
LOUD(libspdm_x509_get_extended_basic_constraints) LOUD(libspdm_x509_get_extended_key_usage)
LOUD(libspdm_x509_get_extension_data) LOUD(libspdm_x509_get_issuer_name) LOUD(libspdm_x509_get_key_usage)
LOUD(libspdm_x509_get_serial_number) LOUD(libspdm_x509_get_signature_algorithm) LOUD(libspdm_x509_get_subject_name)
LOUD(libspdm_x509_get_validity) LOUD(libspdm_x509_get_version) LOUD(libspdm_x509_set_date_time)
LOUD(libspdm_x509_verify_cert) LOUD(libspdm_x509_verify_cert_chain)

// ---- 電源 (止めずにつけたまま) ----

NO(nv_acpi_is_battery_present) NO(nv_allow_runtime_suspend) NO(nv_audio_dynamic_power) NO(nv_disallow_runtime_suspend)
NO(nv_dynamic_power_available) NO(nv_idle_holdoff) NO(nv_is_chassis_notebook) NO(nv_pci_cxl_set_caching)
NO(nv_platform_supports_s0ix) NO(nv_s2idle_pm_configured) NO(os_is_bif_reset_supported) NO(os_pci_remove_supported)
NO(os_supports_kernel_suspend_notifiers)
NOSUP(nv_acpi_d3cold_dsm_for_upstream_port) NOSUP(nv_acpi_get_powersource) NOSUP(nv_indicate_idle)
NOSUP(nv_indicate_not_idle)
LOUD(os_pci_remove)

// ---- 調べもの、ノート PC の画面の切りかえ、I2C ----

NO(nv_i2c_add_adapter) NO(nv_i2c_del_adapter) NO(os_add_record_for_crashLog) NO(os_dbg_breakpoint)
NO(os_delete_record_for_crashLog) NO(os_disable_console_access) NO(os_enable_console_access)
NOSUP(nv_acpi_ddc_method) NOSUP(nv_acpi_dod_method) NOSUP(nv_acpi_mux_method) NOSUP(nv_acpi_rom_method)
NOSUP(nv_emit_tracepoint_gpu_op_event) NOSUP(nv_pci_read_gpu_pdi_from_dvsec) NOSUP(os_allocate_temporary_file)
NOSUP(os_write_file)
LOUD(os_dump_stack)

// ---- NVLink と NVSwitch (サーバーだけ) ----

NO(os_imex_channel_count) NO(os_is_nvswitch_present) NO(os_nv_cap_close_fd) NO(os_nv_cap_create_dir_entry)
NO(os_nv_cap_create_file_entry) NO(os_nv_cap_destroy_entry)
MINUS(os_imex_channel_get) MINUS(os_nv_cap_validate_and_dup_fd)
NOSUP(nv_acquire_fabric_mgmt_cap) NOSUP(nv_dma_init_sysmem_window_for_fabric_access)
LOUD(nv_dma_destroy_sysmem_window_for_fabric_access) LOUD(nvlink_acquire_fabric_mgmt_cap) LOUD(nvlink_acquireLock)
LOUD(nvlink_allocLock) LOUD(nvlink_assert) LOUD(nvlink_free) LOUD(nvlink_freeLock) LOUD(nvlink_get_platform_time)
LOUD(nvlink_is_admin) LOUD(nvlink_is_fabric_manager) LOUD(nvlink_malloc) LOUD(nvlink_memcpy) LOUD(nvlink_memset)
LOUD(nvlink_releaseLock) LOUD(nvlink_sleep) LOUD(nvlink_strcmp) LOUD(nvlink_strcpy) LOUD(nvlink_strlen)
LOUD(nvswitch_os_acquire_fabric_mgmt_cap) LOUD(nvswitch_os_add_client_event) LOUD(nvswitch_os_alloc_contig_memory)
LOUD(nvswitch_os_assert_log) LOUD(nvswitch_os_free) LOUD(nvswitch_os_free_contig_memory)
LOUD(nvswitch_os_get_os_version) LOUD(nvswitch_os_get_pid) LOUD(nvswitch_os_get_platform_time)
LOUD(nvswitch_os_get_platform_time_epoch) LOUD(nvswitch_os_get_supported_register_events_params)
LOUD(nvswitch_os_is_admin) LOUD(nvswitch_os_is_fabric_manager) LOUD(nvswitch_os_is_uuid_in_blacklist)
LOUD(nvswitch_os_malloc_trace) LOUD(nvswitch_os_map_dma_region) LOUD(nvswitch_os_mem_read32)
LOUD(nvswitch_os_mem_write32) LOUD(nvswitch_os_memcpy) LOUD(nvswitch_os_memset) LOUD(nvswitch_os_notify_client_event)
LOUD(nvswitch_os_override_platform) LOUD(nvswitch_os_print) LOUD(nvswitch_os_read_registry_dword)
LOUD(nvswitch_os_remove_client_event) LOUD(nvswitch_os_report_error) LOUD(nvswitch_os_set_dma_mask)
LOUD(nvswitch_os_sleep) LOUD(nvswitch_os_snprintf) LOUD(nvswitch_os_strlen) LOUD(nvswitch_os_strncmp)
LOUD(nvswitch_os_sync_dma_region_for_cpu) LOUD(nvswitch_os_sync_dma_region_for_device)
LOUD(nvswitch_os_unmap_dma_region) LOUD(nvswitch_os_vsnprintf)

// ---- GPU どうしの直接のやりとり ----

NO(nv_dma_get_dev_pagemap) NO(nv_dma_is_map_resource_usable) NO(nv_dma_put_dev_pagemap)
NO(nv_grdma_pci_topology_supported) NO(os_cgroup_for_pid) NO(os_cgroup_get) NO(os_cgroup_get_from_fd)
NO(os_cgroup_implementation) NO(os_cgroup_parent) NO(os_cgroup_put) NO(os_dmem_cgroup_register_region)
NO(os_dmem_cgroup_state_evict_valuable) NO(os_dmem_cgroup_uncharge) NO(os_dmem_cgroup_unregister_region)
NOSUP(nv_alias_pages) NOSUP(nv_dma_import_dma_buf) NOSUP(nv_dma_import_from_fd) NOSUP(nv_dma_import_sgt)
NOSUP(nv_dma_map_mmio) NOSUP(nv_dma_map_peer) NOSUP(nv_register_peer_io_mem) NOSUP(nv_register_sgt)
NOSUP(os_dmem_cgroup_try_charge)
LOUD(nv_dma_release_sgt) LOUD(nv_dma_unmap_mmio) LOUD(nv_dma_unmap_peer) LOUD(nv_unregister_peer_io_mem)
LOUD(nv_unregister_sgt)

// ---- Tegra と Grace (ARM の組みこみとサーバー) ----

NO(nv_control_soc_irqs) NO(nv_get_disp_smmu_stream_ids) NO(nv_pci_tegra_pm_deinit) NO(nv_pci_tegra_pm_init)
NOSUP(nv_enable_clk) NOSUP(nv_get_carveout_info) NOSUP(nv_get_device_memory_config) NOSUP(nv_get_egm_info)
NOSUP(nv_get_max_freq) NOSUP(nv_get_syncpoint_aperture) NOSUP(nv_imp_get_import_data) NOSUP(nv_imp_get_uefi_data)
NOSUP(nv_imp_icc_set_bw) NOSUP(nv_set_freq) NOSUP(nv_tegra_dce_client_ipc_send_recv)
NOSUP(nv_tegra_dce_register_ipc_client) NOSUP(nv_tegra_dce_unregister_ipc_client) NOSUP(os_flush_cpu_cache_all)
NOSUP(os_flush_user_cache) NOSUP(os_get_numa_node_memory_usage) NOSUP(os_iommu_sva_bind) NOSUP(os_numa_add_gpu_memory)
NOSUP(os_numa_memblock_size) NOSUP(os_numa_remove_gpu_memory) NOSUP(os_offline_page_at_address)
NOSUP(os_tegra_igpu_perf_boost)
LOUD(nv_disable_clk) LOUD(nv_dma_cache_invalidate) LOUD(nv_flush_coherent_cpu_cache_range)
LOUD(nv_tegra_get_rm_interface_type) LOUD(os_iommu_sva_unbind)

// ---- UVM (CUDA) ----

NO(nv_schedule_uvm_isr) NO(nv_schedule_uvm_resume_p2p)
NOSUP(nv_schedule_uvm_drain_p2p)
LOUD(nv_uvm_resume) LOUD(nv_uvm_suspend)

// ---- vGPU と仮想化のホスト ----

NO(os_get_grid_csp_support) NO(os_is_grid_supported) NO(os_is_vgx_hyper)
NOSUP(os_call_vgpu_vfio) NOSUP(os_inject_vgx_msi)

// ---- コンパイラが呼ぶもの ----

// clang の -mfunction-return=thunk-extern の行き先。Linux は CPU ごとの手当て (retbleed など) に書きかえる
__asm__(".globl __x86_return_thunk\n.type __x86_return_thunk, @function\n__x86_return_thunk: ret\nint3\n.size __x86_return_thunk, . - __x86_return_thunk");
