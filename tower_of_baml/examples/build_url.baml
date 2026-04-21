function BuildUrl(host: string, path: string, token: string) -> string {
    return "https://" + host + path + "?token=" + token;
}