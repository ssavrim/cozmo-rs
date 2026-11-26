//! Opt-in audit of the user's prepared resources; no proprietary fixture is bundled.
#[test]
#[ignore = "requires COZMO_TEST_RESOURCES pointing at prepared application 3.4.0 assets"]
fn original_animation_and_sound_bank_content() {
    let root = std::env::var("COZMO_TEST_RESOURCES").expect("COZMO_TEST_RESOURCES");
    let library = cozmo::anim::AnimationLibrary::load(&root).unwrap();
    assert_eq!(library.clips.len(), 993);
    assert_eq!(library.groups.len(), 507);
    assert_eq!(library.triggers.len(), 573);
    let banks = cozmo::config::files(cozmo::resources::audio_dir(&root), "bnk").unwrap();
    let hierarchy = cozmo::audiokinetic::Hierarchy::load(banks).unwrap();
    assert!(
        hierarchy.unreadable.is_empty(),
        "{:?}",
        hierarchy.unreadable
    );
}
