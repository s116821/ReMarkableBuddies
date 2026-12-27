//! Local-only first recognition inputs. No adapter, account or submission.
use super::{encode_stock_views, stock_recognition_inputs, StockSourceImages};
use crate::{
    config::product::ExportDestination,
    llm::LLMEngine,
    workflow::orchestrator::source_recognition::{
        reader_metadata_prompt, routing_with_reader_prompt,
    },
};
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};

const SIZES: [(u32, u32); 4] = [(768, 1024), (1404, 748), (1404, 748), (1404, 748)];

pub(crate) fn prepare_rm1_inputs(png: &[u8]) -> Result<()> {
    let StockSourceImages { png, views } = StockSourceImages::from_blank_png(png)?;
    let images = encode_stock_views(views);
    check_views(&png, &images)?;
    for route in [None, Some(ExportDestination::Mem)] {
        let prompt = match route {
            None => reader_metadata_prompt(true),
            Some(destination) => routing_with_reader_prompt(destination, true),
        };
        let mut receiver = Receiver::new(&prompt, &images);
        stock_recognition_inputs(&mut receiver, &images, None, None, route)?;
        receiver.complete()?;
    }
    Ok(())
}

pub(super) fn check_views(png: &[u8], images: &[String]) -> Result<()> {
    ensure!(images.len() == SIZES.len(), "unexpected RM1 view count");
    // Validate what the receiver gets, one view at a time. These bytes only
    // come from the bounded, in-process Blank page renderer.
    let source = image::load_from_memory_with_format(png, image::ImageFormat::Png)?.into_rgba8();
    ensure!(source.dimensions() == (1404, 1872), "unexpected RM1 source");
    for (i, (encoded, size)) in images.iter().zip(SIZES).enumerate() {
        let bytes = STANDARD.decode(encoded)?;
        let view = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)?;
        ensure!((view.width(), view.height()) == size, "unexpected RM1 view");
        if i > 0 {
            // A reordered or duplicated strip could still have the right size.
            // Compare directly against native rows, independently of the crop loop.
            const STRIDE: usize = 1404 * 4;
            let start = [0, 562, 1124][i - 1] * STRIDE;
            ensure!(
                view.as_rgba8().is_some()
                    && view.as_bytes() == &source.as_raw()[start..start + 748 * STRIDE],
                "RM1 detail strip differs from saved page"
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Reset,
    Prompt,
    Image(usize),
    Refused,
}

struct Receiver<'a> {
    prompt: &'a str,
    images: &'a [String],
    next: Step,
}

impl<'a> Receiver<'a> {
    fn new(prompt: &'a str, images: &'a [String]) -> Self {
        Self {
            prompt,
            images,
            next: Step::Reset,
        }
    }

    fn complete(&self) -> Result<()> {
        ensure!(
            self.images.len() == SIZES.len() && self.next == Step::Image(SIZES.len()),
            "incomplete RM1 request"
        );
        Ok(())
    }
}

impl LLMEngine for Receiver<'_> {
    fn clear_content(&mut self) {
        self.next = match self.next {
            Step::Reset => Step::Prompt,
            _ => Step::Refused,
        };
    }

    fn add_text_content(&mut self, text: &str) {
        self.next = match self.next {
            Step::Prompt if !text.is_empty() && text == self.prompt => Step::Image(0),
            _ => Step::Refused,
        };
    }

    fn add_image_content(&mut self, image: &str) {
        self.next = match self.next {
            Step::Image(i) if self.images.get(i).is_some_and(|expected| expected == image) => {
                Step::Image(i + 1)
            }
            _ => Step::Refused,
        };
    }

    fn execute_with_progress(&mut self, _: &mut dyn FnMut() -> Result<()>) -> Result<String> {
        self.execute()
    }

    fn execute_with_handoff(
        &mut self,
        _: &mut dyn FnMut() -> Result<()>,
        _: &mut crate::llm::ModelHandoff<'_>,
    ) -> Result<String> {
        self.execute()
    }

    fn execute_with_deadline(
        &mut self,
        _: &mut dyn FnMut() -> Result<()>,
        _: &mut crate::llm::ModelHandoff<'_>,
        _: std::time::Instant,
    ) -> Result<String> {
        self.execute()
    }

    fn execute(&mut self) -> Result<String> {
        self.next = Step::Refused;
        anyhow::bail!("local RM1 preparation cannot submit")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rm1_initial_requests_require_exactly_one_prompt_and_all_views_in_order() -> Result<()> {
        let images = ["overview", "top", "middle", "bottom"].map(String::from);
        let plain = reader_metadata_prompt(true);
        let shared = routing_with_reader_prompt(ExportDestination::Mem, true);
        assert_ne!(plain, shared);
        for (route, prompt) in [(None, &plain), (Some(ExportDestination::Mem), &shared)] {
            let mut receiver = Receiver::new(prompt, &images);
            stock_recognition_inputs(&mut receiver, &images, None, None, route)?;
            receiver.complete()?;
            assert!(receiver.execute().is_err());
            assert!(receiver.complete().is_err());
            let mut wrong = Receiver::new(prompt, &images);
            stock_recognition_inputs(&mut wrong, &images, None, Some("history"), route)?;
            assert!(wrong.complete().is_err());
        }
        for order in [
            vec![0, 1, 2],
            vec![1, 0, 2, 3],
            vec![0, 2, 1, 3],
            vec![0, 1, 1, 3],
            vec![0, 1, 2, 3, 0],
        ] {
            let parts: Vec<_> = order.into_iter().map(|i| images[i].clone()).collect();
            let mut receiver = Receiver::new(&plain, &images);
            stock_recognition_inputs(&mut receiver, &parts, None, None, None)?;
            assert!(receiver.complete().is_err());
        }
        let mut receiver = Receiver::new(&plain, &images);
        stock_recognition_inputs(
            &mut receiver,
            &images,
            None,
            None,
            Some(ExportDestination::Mem),
        )?;
        assert!(receiver.complete().is_err());
        stock_recognition_inputs(&mut receiver, &images, None, None, None)?;
        assert!(receiver.complete().is_err());
        assert!(check_views(&[], &images).is_err());
        assert!(check_views(&[], &images[..3]).is_err());
        Ok(())
    }
}
