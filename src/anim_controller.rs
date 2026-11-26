//! 30-Hz animation scheduler with separate audio, face and action queues.
use crate::{Result, anim::PreprocessedClip, image, procedural_face::FaceGenerator, protocol::*};
use std::collections::{BTreeMap, VecDeque};
/// Audio frames kept queued on the robot. Its buffer holds about ten frames of sound and the robot discards
/// what does not fit.
pub const LEAD_FRAMES: i64 = 7;
/// Extra lead tolerated before slowing down, to absorb clock drift.
const LEAD_SLACK: i64 = 3;
#[derive(Debug, Clone, Default)]
pub struct AnimationFrame {
    pub audio: Option<Packet>,
    pub image: Option<Packet>,
    pub actions: Vec<Packet>,
}
pub struct AnimationController {
    pub enabled: bool,
    pub procedural_face_enabled: bool,
    pub playing_animation: bool,
    pub streaming_animation: bool,
    pub playing_audio: bool,
    pub image_displayed: bool,
    pub frames_sent: i64,
    pub animation_completed: bool,
    pub audio_completed: bool,
    audio: VecDeque<Packet>,
    images: VecDeque<Option<Packet>>,
    actions: VecDeque<Vec<Packet>>,
    last_image: Packet,
    face: FaceGenerator,
    played_base: Option<i64>,
    played: Option<i64>,
    end_frame: Option<i64>,
    completed_by_count: bool,
    next_frame: f64,
    next_id: u8,
}
impl Default for AnimationController {
    fn default() -> Self {
        Self {
            enabled: false,
            procedural_face_enabled: false,
            playing_animation: false,
            streaming_animation: false,
            playing_audio: false,
            image_displayed: false,
            frames_sent: 0,
            animation_completed: false,
            audio_completed: false,
            audio: VecDeque::new(),
            images: VecDeque::new(),
            actions: VecDeque::new(),
            last_image: DisplayImage {
                image: vec![63, 63],
            }
            .to_packet()
            .unwrap(),
            face: FaceGenerator::default(),
            played_base: None,
            played: None,
            end_frame: None,
            completed_by_count: false,
            next_frame: 0.,
            next_id: 1,
        }
    }
}
impl AnimationController {
    pub fn lead(&self) -> Option<i64> {
        Some(self.frames_sent - (self.played? - self.played_base?))
    }
    pub fn frame_sleeps(&self) -> u32 {
        if self.streaming_animation {
            return 1;
        }
        match self.lead() {
            Some(n) if n < LEAD_FRAMES => 0,
            Some(n) if n > LEAD_FRAMES + LEAD_SLACK => 2,
            _ => 1,
        }
    }
    fn finish(&mut self) {
        self.playing_animation = false;
        self.animation_completed = true;
        self.last_image = DisplayImage {
            image: vec![63, 63],
        }
        .to_packet()
        .unwrap();
    }
    pub fn observe(&mut self, p: &Packet) {
        if let Ok(state) = p.parse::<AnimationState>() {
            let played = state.num_audio_frames_played as i64;
            if self.played_base.is_none() {
                self.played_base = Some(played - self.frames_sent);
            }
            self.played = Some(played);
            if self.end_frame.is_some_and(|end| {
                self.lead()
                    .is_some_and(|lead| lead <= self.frames_sent - end)
            }) {
                self.end_frame = None;
                self.completed_by_count = true;
                self.finish();
            }
        }
        if p.id == AnimationStarted::ID {
            self.playing_animation = true;
        }
        if p.id == AnimationEnded::ID && !self.streaming_animation {
            self.end_frame = None;
            if self.completed_by_count {
                self.completed_by_count = false;
            } else {
                self.finish();
            }
        }
    }
    pub fn play_audio(&mut self, packets: Vec<OutputAudio>) -> Result<()> {
        for p in packets {
            self.audio.push_back(p.to_packet()?);
        }
        self.enabled = true;
        Ok(())
    }
    pub fn display_image(&mut self, image: DisplayImage) -> Result<()> {
        self.last_image = image.to_packet()?;
        self.image_displayed = true;
        Ok(())
    }
    pub fn clear_screen(&mut self) {
        self.image_displayed = false;
        self.last_image = DisplayImage {
            image: vec![63, 63],
        }
        .to_packet()
        .unwrap();
    }
    pub fn cancel(&mut self) -> Result<Vec<Packet>> {
        self.actions.clear();
        self.images.clear();
        self.audio.clear();
        self.playing_animation = false;
        self.streaming_animation = false;
        self.end_frame = None;
        Ok(vec![
            EndAnimation::default().to_packet()?,
            StopAllMotors::default().to_packet()?,
        ])
    }
    pub fn enqueue(&mut self, clip: &PreprocessedClip) -> Result<u8> {
        self.enabled = true;
        let id = self.next_id;
        self.next_id = self.next_id % 255 + 1;
        self.images.push_back(None);
        self.actions
            .push_back(vec![StartAnimation { anim_id: id }.to_packet()?]);
        let start = clip.keyframes.keys().next().copied().unwrap_or(0);
        let mut frames = BTreeMap::<usize, AnimationFrame>::new();
        for (at, packets) in &clip.keyframes {
            let index = ((*at - start) as f64 * 30. / 1000.).round_ties_even() as usize;
            let frame = frames.entry(index).or_default();
            for p in packets {
                if p.id == OutputAudio::ID {
                    frame.audio = Some(p.clone());
                } else if p.id == DisplayImage::ID {
                    frame.image = Some(p.clone());
                } else {
                    frame
                        .actions
                        .retain(|old| old.kind != p.kind || old.id != p.id);
                    frame.actions.push(p.clone());
                }
            }
        }
        let count = frames.keys().last().map(|n| n + 1).unwrap_or(0);
        self.audio.push_back(OutputSilence::default().to_packet()?);
        for i in 0..count {
            let frame = frames.remove(&i).unwrap_or_default();
            self.audio
                .push_back(frame.audio.unwrap_or(OutputSilence::default().to_packet()?));
            self.images.push_back(frame.image);
            self.actions.push_back(frame.actions);
        }
        self.audio.push_back(OutputSilence::default().to_packet()?);
        self.images.push_back(None);
        self.actions
            .push_back(vec![EndAnimation::default().to_packet()?]);
        Ok(id)
    }
    pub fn tick(&mut self, now: f64) -> Result<Vec<Packet>> {
        if !self.enabled || now < self.next_frame {
            return Ok(vec![]);
        }
        let audio = self.audio.pop_front();
        let has_audio = audio.as_ref().is_some_and(|p| p.id == OutputAudio::ID);
        if self.playing_audio && !has_audio {
            self.audio_completed = true;
        }
        self.playing_audio = has_audio;
        let mut packets = vec![audio.unwrap_or(OutputSilence::default().to_packet()?)];
        let mut picture = self.images.pop_front().flatten();
        if picture.is_none()
            && self.procedural_face_enabled
            && !self.playing_animation
            && !self.image_displayed
        {
            if let Some(pixels) = self.face.next_frame(&mut rand::thread_rng()) {
                picture = Some(
                    DisplayImage {
                        image: image::encode(&pixels)?,
                    }
                    .to_packet()?,
                );
            }
        }
        if let Some(image) = picture {
            self.last_image = image;
        }
        packets.push(self.last_image.clone());
        if let Some(actions) = self.actions.pop_front() {
            for p in actions {
                if p.id == StartAnimation::ID {
                    self.streaming_animation = true;
                    self.playing_animation = true;
                    self.completed_by_count = false;
                } else if p.id == EndAnimation::ID {
                    self.streaming_animation = false;
                    self.end_frame = Some(self.frames_sent + 1);
                }
                packets.push(p);
            }
        }
        self.frames_sent += 1;
        let periods = self.frame_sleeps();
        // Keep a fixed timeline: a late tick must not delay all the following frames. Start a new one
        // after a pause, so that no burst of frames follows.
        let base = if now - self.next_frame < 0.1 {
            self.next_frame
        } else {
            now
        };
        self.next_frame = base + periods as f64 / 30.;
        Ok(packets)
    }
}
