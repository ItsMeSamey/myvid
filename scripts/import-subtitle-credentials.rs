// This private, temporary importer is never included in MyVid's package.
#[allow(dead_code)]
mod credentials {
    include!(env!("MYVID_SUBTITLE_CREDENTIALS_PATH"));
}
#[path = "../src/subtitle_config.rs"]
mod config;

fn main() {
    let profile = config::Profile {
        key: credentials::API_KEY.to_owned(),
        user_agent: credentials::USER_AGENT.to_owned(),
        accept: credentials::ACCEPT.to_owned(),
        content_type: credentials::CONTENT_TYPE.to_owned(),
        authorization_prefix: credentials::AUTHORIZATION_PREFIX.to_owned(),
    };
    if !profile.valid() {
        eprintln!("Invalid subtitle credential format");
        std::process::exit(1);
    }
    if config::install(&profile).is_err() {
        eprintln!("Unable to install private subtitle configuration");
        std::process::exit(1);
    }
    println!("Private subtitle configuration installed for this account; reopen MyVid.");
}
