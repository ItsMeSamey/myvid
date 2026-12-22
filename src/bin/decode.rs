use ffmpeg_next as ffmpeg;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    ffmpeg::init()?;
    let path = std::env::args().nth(1).ok_or("usage: myvid-decode MEDIA")?;
    let mut input = ffmpeg::format::input(&path)?;
    let stream = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or("no video stream")?;
    let index = stream.index();
    let time_base = stream.time_base();
    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())?
        .decoder()
        .video()?;
    let mut frame = ffmpeg::util::frame::Video::empty();
    let mut count = 0;
    let mut first = None;
    let mut last = None;
    let mut receive = |decoder: &mut ffmpeg::decoder::Video| -> Result<(), ffmpeg::Error> {
        loop {
            match decoder.receive_frame(&mut frame) {
                Ok(()) => {
                    count += 1;
                    if let Some(ts) = frame.timestamp() {
                        first.get_or_insert(ts);
                        last = Some(ts);
                    }
                }
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                    return Ok(())
                }
                Err(ffmpeg::Error::Eof) => return Ok(()),
                Err(e) => return Err(e),
            }
        }
    };
    for (stream, packet) in input.packets() {
        if stream.index() == index {
            decoder.send_packet(&packet)?;
            receive(&mut decoder)?;
        }
    }
    decoder.send_eof()?;
    receive(&mut decoder)?;
    println!("frames={count} width={} height={} first_pts={first:?} last_pts={last:?} time_base={time_base}", decoder.width(), decoder.height());
    if count == 0 {
        return Err("no decoded frames".into());
    }
    Ok(())
}
