use pinax::{Mirror, ReadyFilter, RefreshOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut mirror = Mirror::open("github.com", "GravionLabs", "pinax")?;
    mirror.refresh(&RefreshOptions::default())?;

    let filter = ReadyFilter {
        ready_label: true,
        ..ReadyFilter::default()
    };
    let answer = mirror.ready(&filter)?;
    println!("as of {:?}", answer.as_of);
    for issue in answer.result {
        println!("#{}  {}", issue.number, issue.title);
    }
    Ok(())
}
