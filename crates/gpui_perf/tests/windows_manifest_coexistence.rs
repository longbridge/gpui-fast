#![cfg(target_os = "windows")]

#[test]
fn fast_and_upstream_platforms_link_into_one_executable() {
    let fast = gpui_platform_fast::application();
    let upstream = gpui_platform_upstream::application();
    drop((fast, upstream));
}
