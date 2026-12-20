//! Shared image policy for task validation, preview and execution.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MatchMode {
    Unique,
    Presence,
}
impl MatchMode {
    pub(super) fn decode(self, picture: &Picture) -> Result<RgbaImage> {
        match self {
            Self::Unique => picture.decode(),
            Self::Presence => picture.decode_monitor(),
        }
    }
}

pub(super) struct Recognition<'a> {
    pub pictures: &'a [Picture],
    pub threshold: u16,
    pub timeout_ms: Option<u32>,
    pub poll_ms: u32,
    pub region: Option<Region>,
    pub mode: MatchMode,
}

impl Action {
    pub(super) fn continue_on_miss(&self) -> bool {
        matches!(
            self,
            Self::ImageClick {
                continue_on_miss: true,
                ..
            }
        )
    }

    pub(super) fn recognition(&self) -> Option<Recognition<'_>> {
        let (pictures, threshold, timeout_ms, poll_ms, region) = match self {
            Self::Find {
                templates,
                threshold,
                timeout_ms,
                poll_ms,
                region,
            }
            | Self::ImageClick {
                templates,
                threshold,
                timeout_ms,
                poll_ms,
                region,
                ..
            } => (templates, *threshold, Some(*timeout_ms), *poll_ms, *region),
            Self::WaitImage {
                templates,
                threshold,
                poll_ms,
                region,
            } => (templates, *threshold, None, *poll_ms, *region),
            _ => return None,
        };
        Some(Recognition {
            pictures,
            threshold,
            timeout_ms,
            poll_ms,
            region,
            mode: if timeout_ms.is_some() {
                MatchMode::Unique
            } else {
                MatchMode::Presence
            },
        })
    }
}

impl Recognition<'_> {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=8).contains(&self.pictures.len()),
            "请粘贴 1 到 8 张候选图片"
        );
        ensure!(
            (500..=1000).contains(&self.threshold),
            "相似阈值须在 50% 到 100% 之间"
        );
        match self.timeout_ms {
            Some(timeout) => {
                ensure!(timeout <= 60_000, "最多等待不能超过 60 秒");
                ensure!(
                    (50..=5000).contains(&self.poll_ms),
                    "重试间隔须在 0.05 到 5 秒之间"
                );
            }
            None => ensure!(
                (250..=60_000).contains(&self.poll_ms),
                "检测间隔须在 0.25 到 60 秒之间"
            ),
        }
        if let Some(region) = self.region {
            ensure!(
                region.width > 0
                    && region.height > 0
                    && region.x.checked_add(region.width).is_some()
                    && region.y.checked_add(region.height).is_some(),
                "请设置有效的搜索区域宽度和高度"
            );
        }
        Ok(())
    }

    pub fn templates(
        &self,
        pixels: &mut u64,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Vec<vision::Template>> {
        let mut fits = self.region.is_none();
        let mut templates = Vec::new();
        for picture in self.pictures {
            check()?;
            let image = self.mode.decode(picture)?;
            *pixels += u64::from(image.width()) * u64::from(image.height());
            ensure!(
                *pixels <= 2_000_000,
                "任务模板总像素超过 200 万，请减少模板"
            );
            fits |= self
                .region
                .is_some_and(|r| image.width() <= r.width && image.height() <= r.height);
            templates.push(vision::Template::for_mode(image, self.mode)?);
        }
        ensure!(fits, "搜索区域比所有候选图都小，请扩大区域或重新截图");
        Ok(templates)
    }

    pub fn prepare(
        &self,
        pixels: &mut u64,
        check: impl FnMut() -> Result<()>,
    ) -> Result<vision::Matcher> {
        let templates = self.templates(pixels, check)?;
        vision::Matcher::for_mode(&templates, self.threshold, self.mode)
    }
}

impl Workflow {
    pub(super) fn validate_pictures(&self) -> Result<()> {
        let mut pixels = 0;
        for (i, step) in self.steps.iter().enumerate().filter(|(_, s)| s.enabled) {
            if let Some(spec) = step.action.recognition() {
                spec.templates(&mut pixels, || Ok(()))
                    .map_err(|e| anyhow::anyhow!("第 {} 步：{e:#}", i + 1))?;
            }
        }
        Ok(())
    }
}

impl Region {
    pub(super) fn crop(self, frame: &RgbaImage) -> Result<RgbaImage> {
        ensure!(
            self.width > 0
                && self.height > 0
                && self
                    .x
                    .checked_add(self.width)
                    .is_some_and(|v| v <= frame.width())
                && self
                    .y
                    .checked_add(self.height)
                    .is_some_and(|v| v <= frame.height()),
            "搜索区域已超出当前窗口"
        );
        Ok(image::imageops::crop_imm(frame, self.x, self.y, self.width, self.height).to_image())
    }
}

pub(super) fn locate(
    frame: &RgbaImage,
    matcher: &vision::Matcher,
    region: Option<Region>,
    mut check: impl FnMut() -> Result<()>,
) -> Result<Option<vision::Hit>> {
    let cropped;
    let (search, ox, oy) = if let Some(r) = region {
        cropped = r.crop(frame)?;
        (&cropped, r.x, r.y)
    } else {
        (frame, 0, 0)
    };
    let mut hit = matcher.find(search, &mut check)?;
    if let Some(hit) = &mut hit {
        hit.x += ox;
        hit.y += oy;
    }
    Ok(hit)
}
